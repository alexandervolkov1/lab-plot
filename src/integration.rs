//! GUI-owned client and bounded control bridge.
use crate::{
    control_panels::{ControlPanels, PanelCommand},
    measurements::{CurrentMeasurement, MeasurementStore},
    plots::{PlotCommand, PlotPane, PlotState},
    tcp_client::*,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::SocketAddr,
    ops::Deref,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};

mod connected;
pub use connected::ConnectionId;

pub const CONTROL_CAPACITY: usize = 256;
pub const EVENTS_PER_FRAME: usize = 256;
pub const JOURNAL_CAPACITY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Ready,
    Stopping,
    Stopped,
}
impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting",
            Self::Ready => "Ready",
            Self::Stopping => "Stopping",
            Self::Stopped => "Stopped",
        }
    }
}
enum Control {
    Panel(PanelCommand),
    Plot(PlotCommand),
    Connect(Endpoint),
    Disconnect,
}
struct Bridge {
    commands: VecDeque<Control>,
    panes: Arc<Vec<PlotPane>>,
    phase: Phase,
    sender: Option<ClientSender>,
    closing: bool,
    connection: u64,
    wait_timeout: Duration,
    waiting: BTreeMap<(u64, u64), Awaiting>,
    measurements: MeasurementStore,
    periods: BTreeMap<String, u64>,
    stream_error: Option<String>,
    measurement_wake: Option<mpsc::SyncSender<()>>,
}

impl Bridge {
    fn notify_measurements(&self) {
        if let Some(wake) = &self.measurement_wake {
            let _ = wake.try_send(());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubscriptionPeriod {
    connection: u64,
    added_by: u64,
}

pub struct MeasurementSnapshot {
    pub period: SubscriptionPeriod,
    pub current: Option<CurrentMeasurement>,
}

pub enum IndicatorMeasurements {
    Disconnected,
    StreamError(String),
    Ready(BTreeMap<String, Option<CurrentMeasurement>>),
}

struct MeasurementView<'a>(MutexGuard<'a, Bridge>);

impl Deref for MeasurementView<'_> {
    type Target = MeasurementStore;

    fn deref(&self) -> &MeasurementStore {
        &self.0.measurements
    }
}
type RequestReply = Result<ResponseData, (RequestFailure, String)>;

struct Awaiting {
    reply: mpsc::SyncSender<RequestReply>,
    missing_reply: RequestFailure,
}
impl Awaiting {
    fn unavailable(&self, reason: &str) -> (RequestFailure, String) {
        (
            self.missing_reply,
            format!("{:?}: {reason}; no automatic retry", self.missing_reply),
        )
    }
}
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub struct ControlSender {
    shared: Arc<Mutex<Bridge>>,
}
impl ControlSender {
    /// The single Steel worker receives a coalesced wake after GUI publication.
    pub fn set_measurement_wake(&self, wake: mpsc::SyncSender<()>) {
        lock(&self.shared).measurement_wake = Some(wake);
    }

    /// Observe one key and its subscription identity under the publication lock.
    pub fn measurement_snapshot(
        &self,
        key: &str,
        expected: Option<SubscriptionPeriod>,
    ) -> Result<MeasurementSnapshot, String> {
        let bridge = lock(&self.shared);
        if expected.is_some_and(|period| period.connection != bridge.connection) {
            return Err("connection changed".into());
        }
        if let Some(error) = &bridge.stream_error {
            return Err(format!("measurement stream invalidated ({error})"));
        }
        match bridge.sender.as_ref().map(ClientSender::state) {
            Some(ClientState::Ready) if !bridge.closing && bridge.phase == Phase::Ready => (),
            Some(ClientState::Stopped(reason)) => {
                return Err(format!("connection stopped ({reason:?})"));
            }
            _ => return Err("connection is not Ready".into()),
        }
        let period = bridge.periods.get(key).map(|id| SubscriptionPeriod {
            connection: bridge.connection,
            added_by: *id,
        });
        if let Some(expected) = expected
            && period != Some(expected)
        {
            return Err("subscription period ended".into());
        }
        let period = period.ok_or("key has no confirmed subscription")?;
        Ok(MeasurementSnapshot {
            period,
            current: bridge.measurements.get(key).cloned(),
        })
    }

    pub(crate) fn control_panel(&self, command: PanelCommand) -> Result<(), String> {
        let mut bridge = lock(&self.shared);
        Self::capacity(&bridge)?;
        bridge.commands.push_back(Control::Panel(command));
        Ok(())
    }

    fn capacity(bridge: &Bridge) -> Result<(), String> {
        if bridge.closing {
            return Err("Application is closing".into());
        }
        if bridge.commands.len() == CONTROL_CAPACITY {
            return Err("GUI command queue is full; command not accepted".into());
        }
        Ok(())
    }
    pub fn plot(&self, command: PlotCommand) -> Result<bool, String> {
        let mut bridge = lock(&self.shared);
        Self::capacity(&bridge)?;
        bridge.commands.push_back(Control::Plot(command));
        Ok(true)
    }
    /// Last GUI-applied pane descriptions, independent of pending controls.
    pub(crate) fn panes(&self) -> Arc<Vec<PlotPane>> {
        lock(&self.shared).panes.clone()
    }
    pub fn connect(&self, address: SocketAddr) -> Result<bool, String> {
        self.connect_endpoint(address.into())
    }
    pub fn connect_endpoint(&self, address: Endpoint) -> Result<bool, String> {
        connected::reject_connection_change()?;
        let mut bridge = lock(&self.shared);
        Self::capacity(&bridge)?;
        if bridge.phase != Phase::Stopped {
            return Err("Disconnect and wait for Stopped before connecting".into());
        }
        bridge.commands.push_back(Control::Connect(address));
        bridge.phase = Phase::Connecting;
        Ok(true)
    }
    pub fn disconnect(&self) -> Result<bool, String> {
        connected::reject_connection_change()?;
        let mut bridge = lock(&self.shared);
        Self::capacity(&bridge)?;
        if matches!(bridge.phase, Phase::Stopped | Phase::Stopping) {
            return Ok(true);
        }
        bridge.commands.push_back(Control::Disconnect);
        bridge.phase = Phase::Stopping;
        bridge.sender = None;
        bridge.notify_measurements();
        Ok(true)
    }
    pub fn status(&self) -> Phase {
        lock(&self.shared).phase
    }
    /// Direct admission to the TCP client's bounded outgoing queue. Does not
    /// await GUI acknowledgement or a server reply. Only short Rust locks are used.
    pub fn request(&self, request: Request) -> Result<u64, String> {
        let bridge = lock(&self.shared);
        let scoped = self.check_scenario_admission(&bridge)?;
        if bridge.closing || bridge.phase != Phase::Ready {
            return Err("Connection is not Ready; request not sent".into());
        }
        bridge
            .sender
            .as_ref()
            .ok_or("Connection unavailable")?
            .request(request)
            .map_err(|e| {
                let prefix = if scoped { "NotSent: " } else { "" };
                format!("{prefix}Request not accepted: {e:?}")
            })
    }

    /// Called on the Steel worker, never on the eframe thread. Admission and
    /// waiter insertion share update's lock: even an immediate reply cannot race.
    /// The bounded wait below holds no mutex and does no network I/O.
    pub fn request_wait(&self, request: Request) -> Result<ResponseData, String> {
        let missing_reply = request.missing_reply_failure();
        let (tx, rx) = mpsc::sync_channel(1);
        let (key, timeout) = {
            let mut bridge = lock(&self.shared);
            self.check_scenario_admission(&bridge)?;
            if bridge.closing || bridge.phase != Phase::Ready {
                return Err("NotSent: connection is not Ready".into());
            }
            if bridge.waiting.len() >= CONTROL_CAPACITY {
                return Err("NotSent: response waiter capacity exceeded".into());
            }
            let id = bridge
                .sender
                .as_ref()
                .ok_or("NotSent: connection unavailable")?
                .request(request)
                .map_err(|e| format!("NotSent: request not accepted: {e:?}"))?;
            let key = (bridge.connection, id);
            bridge.waiting.insert(
                key,
                Awaiting {
                    reply: tx,
                    missing_reply,
                },
            );
            (key, bridge.wait_timeout)
        };
        let result = match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => {
                let waiter = lock(&self.shared).waiting.remove(&key);
                // A reply may have won the race with the timeout. It was sent
                // under the same lock before removing the waiter.
                rx.try_recv().unwrap_or_else(|_| {
                    let reason = "response delivery deadline expired or application closed";
                    Err(waiter.map_or_else(
                        || (missing_reply, format!("{missing_reply:?}: {reason}")),
                        |w| w.unavailable(reason),
                    ))
                })
            }
        };
        match result {
            Ok(data) => {
                if matches!(&data, ResponseData::Error(e) if e.error == "outcome_unknown") {
                    connected::remember_uncertain("Server error: outcome_unknown");
                }
                Ok(data)
            }
            Err((failure, error)) => {
                if failure == RequestFailure::OutcomeUnknown {
                    connected::remember_uncertain(&error);
                }
                Err(error)
            }
        }
    }
}

#[derive(Debug)]
pub enum JournalResult {
    Message(String),
    Response(Response),
    RequestFailed { id: u64, failure: RequestFailure },
    ServerError(ServerError),
}
#[derive(Debug)]
pub struct JournalEntry {
    pub connection: u64,
    pub received_at: std::time::SystemTime,
    pub result: JournalResult,
}
impl JournalEntry {
    pub fn request_id(&self) -> Option<u64> {
        match &self.result {
            JournalResult::Response(r) => Some(r.id),
            JournalResult::RequestFailed { id, .. } => Some(*id),
            _ => None,
        }
    }
}

pub struct Integration {
    pub controls: ControlPanels,
    shared: Arc<Mutex<Bridge>>,
    client: Option<Client>,
    options: ClientOptions,
    terminal_received: bool,
    pub connection: u64,
    pub reason: Option<String>,
    pub stream_error: Option<String>,
    pub subscriptions: BTreeSet<String>,
    pub journal: VecDeque<JournalEntry>,
    pub evicted: u64,
}
impl Default for Integration {
    fn default() -> Self {
        Self::new(ClientOptions::default())
    }
}
impl Integration {
    pub fn new(options: ClientOptions) -> Self {
        Self {
            controls: ControlPanels::default(),
            shared: Arc::new(Mutex::new(Bridge {
                commands: VecDeque::new(),
                panes: PlotPane::initial(),
                phase: Phase::Stopped,
                sender: None,
                closing: false,
                connection: 0,
                wait_timeout: options
                    .request_timeout
                    .saturating_mul(2)
                    .saturating_add(Duration::from_secs(5)),
                waiting: BTreeMap::new(),
                measurements: MeasurementStore::default(),
                periods: BTreeMap::new(),
                stream_error: None,
                measurement_wake: None,
            })),
            client: None,
            options,
            terminal_received: false,
            connection: 0,
            reason: None,
            stream_error: None,
            subscriptions: BTreeSet::new(),
            journal: VecDeque::new(),
            evicted: 0,
        }
    }
    pub fn sender(&self) -> ControlSender {
        ControlSender {
            shared: self.shared.clone(),
        }
    }
    pub fn phase(&self) -> Phase {
        self.sender().status()
    }
    /// Short-lived read access. Release this view before calling the bridge again.
    pub fn measurements(&self) -> impl Deref<Target = MeasurementStore> + '_ {
        MeasurementView(lock(&self.shared))
    }

    /// Ephemeral GUI snapshot. A present key is a confirmed subscription,
    /// including when its first observation has yet to arrive.
    pub fn indicator_measurements(&self) -> IndicatorMeasurements {
        let keys: BTreeSet<_> = self
            .controls
            .panels
            .iter()
            .flat_map(|panel| &panel.controls)
            .filter_map(|control| control.binding.as_ref().map(|binding| binding.key.as_str()))
            .collect();
        let bridge = lock(&self.shared);
        if let Some(error) = &bridge.stream_error {
            return IndicatorMeasurements::StreamError(error.clone());
        }
        if bridge.closing || bridge.phase != Phase::Ready {
            return IndicatorMeasurements::Disconnected;
        }
        match bridge.sender.as_ref().map(ClientSender::state) {
            Some(ClientState::Ready) => (),
            Some(ClientState::Stopped(reason)) if reason != StopReason::Shutdown => {
                drop(bridge);
                return IndicatorMeasurements::StreamError(format!("{reason:?}"));
            }
            _ => return IndicatorMeasurements::Disconnected,
        }
        IndicatorMeasurements::Ready(
            keys.into_iter()
                .filter(|key| bridge.periods.contains_key(*key))
                .map(|key| (key.to_owned(), bridge.measurements.get(key).cloned()))
                .collect(),
        )
    }
    fn record(&mut self, result: JournalResult) {
        if self.journal.len() == JOURNAL_CAPACITY {
            self.journal.pop_front();
            self.evicted = self.evicted.saturating_add(1);
        }
        self.journal.push_back(JournalEntry {
            connection: self.connection,
            received_at: std::time::SystemTime::now(),
            result,
        });
    }
    /// Prevent new commands, then let GUI updates drain final results and reap
    /// the worker. Called only after the existing unsaved-script close decision.
    pub fn begin_close(&mut self) {
        let mut bridge = lock(&self.shared);
        bridge.measurements.clear();
        bridge.closing = true;
        bridge.commands.clear();
        bridge.sender = None;
        if let Some(client) = &self.client {
            client.request_shutdown();
            bridge.phase = Phase::Stopping;
        } else {
            bridge.phase = Phase::Stopped;
        }
        bridge.notify_measurements();
    }
    pub fn is_closed(&self) -> bool {
        self.client.is_none() && lock(&self.shared).closing
    }

    fn mark_stopping(&mut self, bridge: &mut Bridge, plots: &mut PlotState) {
        bridge.phase = Phase::Stopping;
        bridge.sender = None;
        bridge.measurements.clear();
        plots.break_bound();
    }

    fn set_terminal_reason(&mut self, reason: &StopReason) {
        let text = format!("{reason:?}");
        if *reason != StopReason::Shutdown && self.stream_error.is_none() {
            self.stream_error = Some(text.clone());
        }
        self.reason = Some(text);
    }

    /// Controls are drained before observations under the same short bridge lock
    /// used for request admission. Thus a bind preceding subscribe cannot race
    /// behind its measurements. No socket I/O or wait for a live worker occurs
    /// under this lock; a finished worker can be reaped below.
    pub fn update(&mut self, plots: &mut PlotState) -> usize {
        let shared = self.shared.clone();
        let mut bridge = lock(&shared);
        let previous_phase = bridge.phase;
        let mut measurements_changed = false;
        // Inspect out-of-band state before processing a backlog. A stopped
        // or overflowing worker must not leave current observations available.
        match self.client.as_ref().map(Client::state) {
            Some(ClientState::Stopped(reason)) => {
                self.set_terminal_reason(&reason);
                self.mark_stopping(&mut bridge, plots);
            }
            Some(ClientState::Stopping) => self.mark_stopping(&mut bridge, plots),
            _ if bridge.phase == Phase::Stopping => self.mark_stopping(&mut bridge, plots),
            _ => {}
        }
        if bridge.phase != Phase::Ready || self.stream_error.is_some() {
            bridge.measurements.clear();
        }
        while let Some(command) = bridge.commands.pop_front() {
            match command {
                Control::Panel(command) => {
                    self.controls.apply(command);
                }
                Control::Plot(command) => {
                    let known_boolean = match &command {
                        PlotCommand::Bind { name, key }
                            if bridge.measurements.get(key).is_some_and(|entry| {
                                matches!(
                                    entry.measurement.reading,
                                    Reading::Value {
                                        value: ScalarValue::Boolean(_),
                                        ..
                                    }
                                )
                            }) =>
                        {
                            Some(name.clone())
                        }
                        _ => None,
                    };
                    if let Err(error) = plots.apply(command) {
                        self.record(JournalResult::Message(error));
                    } else if let Some(name) = known_boolean
                        && let Some(error) = plots.reject_boolean_binding(&name)
                    {
                        self.record(JournalResult::Message(error));
                    }
                }
                Control::Connect(address) => {
                    self.connection += 1;
                    bridge.connection = self.connection;
                    self.reason = None;
                    self.stream_error = None;
                    self.subscriptions.clear();
                    bridge.measurements.clear();
                    bridge.periods.clear();
                    self.terminal_received = false;
                    plots.break_bound();
                    match Client::start_endpoint(address, self.options.clone()) {
                        Ok(client) => {
                            bridge.sender = Some(client.sender());
                            self.client = Some(client);
                        }
                        Err(error) => {
                            let error = format!("Connection could not start: {error}");
                            self.reason = Some(error.clone());
                            bridge.phase = Phase::Stopped;
                            self.record(JournalResult::Message(error));
                        }
                    }
                }
                Control::Disconnect => {
                    if let Some(client) = &self.client {
                        client.request_shutdown();
                    }
                    plots.break_bound();
                }
            }
        }
        bridge.panes = plots.pane_snapshot();
        let mut count = 0;
        while count < EVENTS_PER_FRAME {
            let Some((event, ready)) = self
                .client
                .as_ref()
                .and_then(Client::try_recv_with_readiness)
            else {
                break;
            };
            if bridge.phase == Phase::Ready && !ready {
                self.mark_stopping(&mut bridge, plots);
            }
            count += 1;
            match event {
                ClientEvent::Ready => {
                    if ready && bridge.phase == Phase::Connecting {
                        bridge.phase = Phase::Ready;
                    }
                    self.record(JournalResult::Message("Ready".into()));
                }
                ClientEvent::Measurement(measurement) => {
                    if bridge.phase != Phase::Ready
                        || self.stream_error.is_some()
                        || !self.subscriptions.contains(&measurement.key)
                    {
                        continue;
                    }
                    let observation = Arc::new(measurement);
                    if let Err(error) = bridge
                        .measurements
                        .accept(self.connection, Arc::clone(&observation))
                    {
                        self.mark_stopping(&mut bridge, plots);
                        self.stream_error = Some(error.into());
                        self.record(JournalResult::Message(error.into()));
                        if let Some(client) = &self.client {
                            client.request_shutdown();
                        }
                        continue;
                    }
                    measurements_changed = true;
                    if let Reading::Error(error) = &observation.reading {
                        self.record(JournalResult::Message(format!(
                            "{} at {}: {error}",
                            observation.key, observation.completed_at_unix_ms
                        )));
                    }
                    for error in plots.measurement_shared(&observation) {
                        self.record(JournalResult::Message(error));
                    }
                }
                ClientEvent::Response(response) => {
                    if let Some(waiter) = bridge.waiting.remove(&(self.connection, response.id)) {
                        let _ = waiter.reply.try_send(Ok(response.data.clone()));
                    }
                    if let ResponseData::Subscriptions(keys) = &response.data {
                        let next: BTreeSet<_> = keys.iter().cloned().collect();
                        for removed in self.subscriptions.difference(&next) {
                            plots.break_key(removed);
                            bridge.measurements.remove(removed);
                            bridge.periods.remove(removed);
                        }
                        for added in next.difference(&self.subscriptions) {
                            bridge.periods.insert(added.clone(), response.id);
                        }
                        measurements_changed |= next != self.subscriptions;
                        self.subscriptions = next;
                    }
                    self.record(JournalResult::Response(response));
                }
                ClientEvent::RequestFailed { id, failure } => {
                    if let Some(waiter) = bridge.waiting.remove(&(self.connection, id)) {
                        let _ = waiter.reply.try_send(Err((
                            failure,
                            format!("{failure:?}: connection {}; request {id}", self.connection),
                        )));
                    }
                    self.record(JournalResult::RequestFailed { id, failure })
                }
                ClientEvent::ServerError(error) => {
                    if matches!(
                        error.error.as_str(),
                        "observation_data_lost" | "observation_stream_closed"
                    ) {
                        self.stream_error = Some(error.error.clone());
                        bridge.measurements.clear();
                        plots.break_bound();
                    }
                    self.record(JournalResult::ServerError(error));
                }
                ClientEvent::Stopped(reason) => {
                    for (_, waiter) in std::mem::take(&mut bridge.waiting) {
                        let _ = waiter
                            .reply
                            .try_send(Err(waiter.unavailable("connection stopped")));
                    }
                    self.set_terminal_reason(&reason);
                    self.record(JournalResult::Message(format!("Stopped: {reason:?}")));
                    self.terminal_received = true;
                    self.subscriptions.clear();
                    bridge.measurements.clear();
                    bridge.periods.clear();
                    plots.break_bound();
                }
            }
        }
        if self.terminal_received && self.client.as_ref().is_some_and(Client::is_finished) {
            // is_finished guarantees Drop's join cannot wait on network work.
            self.client.take();
            bridge.sender = None;
            bridge.phase = Phase::Stopped;
        }
        if bridge.stream_error != self.stream_error {
            bridge.stream_error.clone_from(&self.stream_error);
            measurements_changed = true;
        }
        if measurements_changed || bridge.phase != previous_phase {
            bridge.notify_measurements();
        }
        count
    }
}

impl Drop for Integration {
    fn drop(&mut self) {
        let mut bridge = lock(&self.shared);
        bridge.closing = true;
        bridge.sender = None;
        bridge.notify_measurements();
        for (_, waiter) in std::mem::take(&mut bridge.waiting) {
            let _ = waiter
                .reply
                .try_send(Err(waiter.unavailable("application closed")));
        }
        // Release bridge before Client's bounded shutdown/join.
    }
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_support;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{thread, time::Instant};
    use test_support::*;

    fn until(c: &mut Integration, p: &mut PlotState, condition: impl Fn(&Integration) -> bool) {
        let start = Instant::now();
        loop {
            c.update(p);
            if condition(c) {
                return;
            }
            assert!(start.elapsed() < WAIT);
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn waiting_queued_mutation_is_not_sent_and_inflight_mutation_is_unknown() {
        let (seen_tx, seen_rx) = mpsc::channel();
        let (address, server) = mock(move |mut s| {
            hello(&mut s);
            read(&mut s);
            seen_tx.send(()).unwrap();
            until_closed(&mut s);
        });
        let mut c = Integration::new(ClientOptions {
            pending_capacity: 1,
            ..Default::default()
        });
        let mut p = PlotState::default();
        c.sender().connect(address).unwrap();
        until(&mut c, &mut p, |c| c.phase() == Phase::Ready);
        let tx = c.sender();
        let first =
            thread::spawn(move || tx.request_wait(Request::InvokeAction { key: "a".into() }));
        seen_rx.recv_timeout(WAIT).unwrap();
        let tx = c.sender();
        let second = thread::spawn(move || {
            tx.request_wait(Request::Components {
                command: serde_json::json!({"action":"save"}),
            })
        });
        until(&mut c, &mut p, |c| lock(&c.shared).waiting.len() == 2);
        c.begin_close();
        until(&mut c, &mut p, Integration::is_closed);
        assert!(
            first
                .join()
                .unwrap()
                .unwrap_err()
                .contains("OutcomeUnknown")
        );
        assert!(second.join().unwrap().unwrap_err().contains("NotSent"));
        server.join().unwrap();
    }
    #[test]
    fn delivery_timeout_without_gui_pumping_removes_waiter_and_preserves_uncertainty() {
        let (seen_tx, seen_rx) = mpsc::channel();
        let (address, server) = mock(move |mut s| {
            hello(&mut s);
            read(&mut s);
            seen_tx.send(()).unwrap();
            until_closed(&mut s);
        });
        let mut c = Integration::default();
        let mut p = PlotState::default();
        c.sender().connect(address).unwrap();
        until(&mut c, &mut p, |c| c.phase() == Phase::Ready);
        lock(&c.shared).wait_timeout = Duration::from_millis(100);
        let tx = c.sender();
        let task = thread::spawn(move || {
            tx.request_wait(Request::Components {
                command: serde_json::json!({"action":"list"}),
            })
        });
        seen_rx.recv_timeout(WAIT).unwrap();
        assert!(task.join().unwrap().unwrap_err().contains("OutcomeUnknown"));
        assert!(lock(&c.shared).waiting.is_empty());
        c.begin_close();
        until(&mut c, &mut p, Integration::is_closed);
        server.join().unwrap();
    }
    #[test]
    fn dropping_integration_wakes_waiters_without_gui_delivery() {
        for (request, failure) in [
            (Request::Get { key: "a".into() }, "ResponseUnavailable"),
            (
                Request::Components {
                    command: serde_json::json!({"action":"save"}),
                },
                "OutcomeUnknown",
            ),
        ] {
            let (seen_tx, seen_rx) = mpsc::channel();
            let (address, server) = mock(move |mut s| {
                hello(&mut s);
                read(&mut s);
                seen_tx.send(()).unwrap();
                until_closed(&mut s);
            });
            let mut c = Integration::default();
            let mut p = PlotState::default();
            c.sender().connect(address).unwrap();
            until(&mut c, &mut p, |c| c.phase() == Phase::Ready);
            let tx = c.sender();
            let task = thread::spawn(move || tx.request_wait(request));
            seen_rx.recv_timeout(WAIT).unwrap();
            drop(c);
            assert_eq!(
                task.join().unwrap().unwrap_err(),
                format!("{failure}: application closed; no automatic retry")
            );
            server.join().unwrap();
        }
    }

    #[test]
    fn stream_failures_stop_points_and_finalize_set_without_retry() {
        for (error, stop_reason) in [
            (
                Some("observation_data_lost"),
                StopReason::ObservationDataLost,
            ),
            (
                Some("observation_stream_closed"),
                StopReason::ObservationStreamClosed,
            ),
            (None, StopReason::Eof),
        ] {
            let (address, server) = mock(move |mut socket| {
                hello(&mut socket);
                read(&mut socket);
                send(&mut socket, json!({"id":2,"status":"ok","keys":["a"]}));
                send(
                    &mut socket,
                    json!({"event":"measurement","status":"ok","key":"a","value":1,"unit":"degC","completed_at_unix_ms":1000}),
                );
                assert_eq!(
                    read(&mut socket),
                    json!({"id":3,"op":"set","key":"power","value":20})
                );
                send(
                    &mut socket,
                    json!({"event":"measurement","status":"ok","key":"a","value":2,"unit":"degC","completed_at_unix_ms":2000}),
                );
                if let Some(error) = error {
                    send(&mut socket, json!({"status":"error","error":error}));
                } else {
                    socket
                        .get_mut()
                        .shutdown(std::net::Shutdown::Write)
                        .unwrap();
                }
                until_closed(&mut socket);
            });
            let mut connection = Integration::default();
            let mut plots = PlotState::default();
            plots
                .apply(PlotCommand::Add {
                    name: "A".into(),
                    unit: "degC".into(),
                })
                .unwrap();
            plots
                .apply(PlotCommand::Bind {
                    name: "A".into(),
                    key: "a".into(),
                })
                .unwrap();
            let sender = connection.sender();
            sender.connect(address).unwrap();
            until(&mut connection, &mut plots, |c| c.phase() == Phase::Ready);
            sender
                .request(Request::Subscribe {
                    keys: vec!["a".into()],
                })
                .unwrap();
            until(&mut connection, &mut plots, |c| {
                c.measurements().get("a").is_some()
            });
            assert_eq!(plots.series["A"].points.len(), 1);
            sender
                .request(Request::Set {
                    key: "power".into(),
                    value: ScalarValue::Integer(20),
                })
                .unwrap();
            server.join().unwrap();
            // The socket closes before the worker publishes Stopped. Wait for
            // the worker to finish without draining the queued measurement.
            let client = connection.client.as_ref().unwrap();
            let deadline = Instant::now() + WAIT;
            while !client.is_finished() {
                assert!(
                    Instant::now() < deadline,
                    "worker did not finish: {:?}",
                    client.state()
                );
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(client.state(), ClientState::Stopped(stop_reason));
            // Drain the measurement, request result, Stopped and any server error.
            assert_eq!(
                connection.update(&mut plots),
                3 + usize::from(error.is_some())
            );
            assert_eq!(connection.phase(), Phase::Stopped);
            assert_eq!(connection.measurements().iter().len(), 0);
            assert!(connection.stream_error.is_some());
            assert_eq!(plots.series["A"].points.len(), 1);
            let finals: Vec<_> = connection
                .journal
                .iter()
                .filter(|e| e.request_id() == Some(3))
                .collect();
            assert_eq!(finals.len(), 1);
            assert!(matches!(
                finals[0].result,
                JournalResult::RequestFailed {
                    failure: RequestFailure::OutcomeUnknown,
                    ..
                }
            ));
            if let Some(error) = error {
                assert!(connection.journal.iter().any(|e| e.text().contains(error)));
            }
            let persistent = connection.stream_error.clone();
            for _ in 0..201 {
                sender
                    .plot(PlotCommand::Bind {
                        name: "missing".into(),
                        key: "a".into(),
                    })
                    .unwrap();
            }
            connection.update(&mut plots);
            assert_eq!(connection.stream_error, persistent);
            assert!(connection.evicted > 0);
            assert!(sender.request(Request::Ping).is_err());
            assert_eq!(connection.measurements().iter().len(), 0);
        }
    }
}
