//! GUI-owned client and bounded control bridge. Measurements never enter Steel.
use crate::{
    control_panels::{ControlPanels, PanelCommand},
    measurements::MeasurementStore,
    plots::{PlotCommand, PlotPane, PlotState},
    tcp_client::*,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};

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
}
struct Awaiting {
    reply: mpsc::SyncSender<Result<ResponseData, String>>,
    missing_reply: RequestFailure,
}
impl Awaiting {
    fn unavailable(&self, reason: &str) -> String {
        format!("{:?}: {reason}; no automatic retry", self.missing_reply)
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
        let mut bridge = lock(&self.shared);
        Self::capacity(&bridge)?;
        if matches!(bridge.phase, Phase::Stopped | Phase::Stopping) {
            return Ok(true);
        }
        bridge.commands.push_back(Control::Disconnect);
        bridge.phase = Phase::Stopping;
        bridge.sender = None;
        Ok(true)
    }
    pub fn status(&self) -> Phase {
        lock(&self.shared).phase
    }
    /// Direct admission to the TCP client's bounded outgoing queue. Does not
    /// await GUI acknowledgement or a server reply. Only short Rust locks are used.
    pub fn request(&self, request: Request) -> Result<u64, String> {
        let bridge = lock(&self.shared);
        if bridge.closing || bridge.phase != Phase::Ready {
            return Err("Connection is not Ready; request not sent".into());
        }
        bridge
            .sender
            .as_ref()
            .ok_or("Connection unavailable")?
            .request(request)
            .map_err(|e| format!("Request not accepted: {e:?}"))
    }

    /// Called on the Steel worker, never on the eframe thread. Admission and
    /// waiter insertion share update's lock: even an immediate reply cannot race.
    /// The bounded wait below holds no mutex and does no network I/O.
    pub fn request_wait(&self, request: Request) -> Result<ResponseData, String> {
        let missing_reply = request.missing_reply_failure();
        let (tx, rx) = mpsc::sync_channel(1);
        let (key, timeout) = {
            let mut bridge = lock(&self.shared);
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
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => {
                let waiter = lock(&self.shared).waiting.remove(&key);
                // A reply may have won the race with the timeout. It was sent
                // under the same lock before removing the waiter.
                if let Ok(result) = rx.try_recv() {
                    return result;
                }
                let reason = "response delivery deadline expired or application closed";
                Err(waiter.map_or_else(
                    || format!("{missing_reply:?}: {reason}"),
                    |w| w.unavailable(reason),
                ))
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
    measurements: MeasurementStore,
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
            })),
            client: None,
            options,
            terminal_received: false,
            connection: 0,
            reason: None,
            stream_error: None,
            subscriptions: BTreeSet::new(),
            measurements: MeasurementStore::default(),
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
    pub fn measurements(&self) -> &MeasurementStore {
        &self.measurements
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
        self.measurements.clear();
        let mut bridge = lock(&self.shared);
        bridge.closing = true;
        bridge.commands.clear();
        bridge.sender = None;
        if let Some(client) = &self.client {
            client.request_shutdown();
            bridge.phase = Phase::Stopping;
        } else {
            bridge.phase = Phase::Stopped;
        }
    }
    pub fn is_closed(&self) -> bool {
        self.client.is_none() && lock(&self.shared).closing
    }

    fn mark_stopping(&mut self, bridge: &mut Bridge, plots: &mut PlotState) {
        bridge.phase = Phase::Stopping;
        bridge.sender = None;
        self.measurements.clear();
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
            self.measurements.clear();
        }
        while let Some(command) = bridge.commands.pop_front() {
            match command {
                Control::Panel(command) => {
                    self.controls.apply(command);
                }
                Control::Plot(command) => {
                    let known_boolean = match &command {
                        PlotCommand::Bind { name, key }
                            if self.measurements.get(key).is_some_and(|entry| {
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
                    self.measurements.clear();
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
                    if let Err(error) = self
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
                            self.measurements.remove(removed);
                        }
                        self.subscriptions = next;
                    }
                    self.record(JournalResult::Response(response));
                }
                ClientEvent::RequestFailed { id, failure } => {
                    if let Some(waiter) = bridge.waiting.remove(&(self.connection, id)) {
                        let _ = waiter.reply.try_send(Err(format!(
                            "{failure:?}: connection {}; request {id}",
                            self.connection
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
                        self.measurements.clear();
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
                    self.measurements.clear();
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
        count
    }
}

impl Drop for Integration {
    fn drop(&mut self) {
        let mut bridge = lock(&self.shared);
        bridge.closing = true;
        bridge.sender = None;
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
