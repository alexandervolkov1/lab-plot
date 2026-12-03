use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use steel::{
    RootedSteelVal, SteelVal,
    steel_vm::{
        builtin::{Arity, BuiltInFunctionType, BuiltInModule, get_function_metadata},
        engine::Engine,
        register_fn::RegisterFn,
    },
};

use lab_plot::{
    integration::{ConnectionId, ControlSender},
    steel_api::{exact_u64, scalar},
};

use super::{
    bounded_text, results,
    scenario_control::{ScenarioControl, ScenarioSnapshot, ScenarioState, ScenarioWait},
};

mod latest;
use latest::{Latest, Observation};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ready {
    Start(u64),
    Resume { scenario: u64, suspension: u64 },
    Measure { scenario: u64, suspension: u64 },
}

impl Ready {
    fn wait_ids(self) -> Option<(u64, u64)> {
        match self {
            Self::Start(_) => None,
            Self::Resume {
                scenario,
                suspension,
            }
            | Self::Measure {
                scenario,
                suspension,
            } => Some((scenario, suspension)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next {
    Idle,
    Ready(Ready),
    Timer(Instant),
}

struct Scheduled {
    id: u64,
    thunk: RootedSteelVal,
    committed: bool,
}

struct Suspension {
    suspension: u64,
    condition: WaitCondition,
}

enum WaitCondition {
    Timer(Instant),
    Latest(Latest),
}

struct Waiting {
    id: u64,
    suspension: Suspension,
    continuation: RootedSteelVal,
}

enum Slice {
    Entering,
    Executing,
    Yielding(Suspension),
}

struct Running {
    id: u64,
    slice: Slice,
    exit: Option<RootedSteelVal>,
    exit_installed: bool,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Scheduled(Scheduled),
    Running(Running),
    Waiting(Waiting),
    Completed(u64, String),
    Failed(u64, String),
    Cancelled(u64),
}

#[derive(Clone, Copy, Default)]
enum ScenarioScope {
    #[default]
    Independent,
    Connected(ConnectionId),
}

#[derive(Default)]
struct Registry {
    state: State,
    scope: ScenarioScope,
    uncertain: Option<String>,
    last_scenario: u64,
    last_suspension: u64,
    measurements: Option<ControlSender>,
    in_predicate: bool,
    control: ScenarioControl,
    started_at: Option<Instant>,
    finished_at: Option<Instant>,
}

thread_local! {
    // Like SteelCallbacks, all registry access takes place on the Engine thread.
    static REGISTRY: RefCell<Option<Registry>> = const { RefCell::new(None) };
}

pub(super) struct Runtime {
    dispatch: RootedSteelVal,
    resume: RootedSteelVal,
    predicate: RootedSteelVal,
}

impl Runtime {
    #[cfg(test)]
    pub(super) fn new(engine: &mut Engine) -> Self {
        Self::with_measurements(engine, None)
    }

    #[cfg(test)]
    pub(super) fn with_measurements(
        engine: &mut Engine,
        measurements: Option<ControlSender>,
    ) -> Self {
        Self::with_control(engine, measurements, ScenarioControl::default())
    }

    pub(super) fn with_control(
        engine: &mut Engine,
        measurements: Option<ControlSender>,
        control: ScenarioControl,
    ) -> Self {
        let mut native = BuiltInModule::new("scenario-runtime");
        native
            .register_fn("schedule!", schedule)
            .register_fn("schedule-connected!", schedule_connected)
            .register_fn("install-exit!", install_exit)
            .register_fn("take-exit!", take_exit)
            .register_fn("prepare-wait!", prepare_wait)
            .register_fn("entered!", entered)
            .register_fn("check-scope!", check_scope)
            .register_fn("prepare-measurement!", prepare_measurement);
        let args = [
            "schedule!",
            "install-exit!",
            "take-exit!",
            "prepare-wait!",
            "entered!",
            "check-scope!",
            "prepare-measurement!",
            "schedule-connected!",
        ]
        .map(|name| native.get(name.into()));
        let factory = engine
            .compile_and_run_raw_program(include_str!("scenario.scm"))
            .expect("valid scenario dispatcher")
            .pop()
            .expect("scenario dispatcher factory");
        let SteelVal::ListV(procedures) = engine
            .call_function_with_args(factory, args.into())
            .expect("scenario dispatcher procedures")
        else {
            unreachable!("scenario dispatcher factory returns a list")
        };
        let runtime = Self {
            dispatch: procedures[0].as_rooted(),
            resume: procedures[1].as_rooted(),
            predicate: procedures[5].as_rooted(),
        };
        engine.register_value("scenario/start!", procedures[2].clone());
        engine.register_value("scenario/sleep!", procedures[3].clone());
        engine.register_value("scenario/wait-until!", procedures[4].clone());
        engine.register_value("scenario/start-connected!", procedures[6].clone());
        engine.register_fn("scenario/status", status);
        engine.register_fn("scenario/cancel!", cancel);
        REGISTRY.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Registry {
                measurements,
                control,
                ..Registry::default()
            });
        });
        runtime
    }

    pub(super) fn evaluation_finished(&self, success: bool) {
        with_registry(|registry| {
            if let State::Scheduled(scheduled) = &mut registry.state
                && !scheduled.committed
            {
                if success {
                    scheduled.committed = true;
                } else {
                    let id = scheduled.id;
                    registry.set_state(State::Cancelled(id));
                }
            }
            Ok(())
        })
        .expect("scenario runtime installed");
    }

    pub(super) fn next(&self, now: Instant) -> Next {
        with_registry(|registry| {
            if matches!(
                &registry.state,
                State::Waiting(_)
                    | State::Scheduled(Scheduled {
                        committed: true,
                        ..
                    })
            ) {
                registry.fail_disconnected(None);
            }
            Ok(registry.next(now))
        })
        .expect("scenario runtime installed")
    }

    pub(super) fn cancel_requested(&self) {
        with_registry(|registry| {
            if let Some(id) = registry.control.pending_cancel() {
                registry.cancel(Some(id));
            }
            Ok(())
        })
        .expect("scenario runtime installed");
    }

    pub(super) fn run(&self, engine: &mut Engine, ready: Ready, now: Instant) -> bool {
        let valid = with_registry(|registry| {
            if matches!(registry.scope, ScenarioScope::Independent) {
                return Ok(true);
            }
            if let Some(id) = registry.control.pending_cancel() {
                registry.cancel(Some(id));
            }
            let current = match (&registry.state, ready) {
                (State::Scheduled(scheduled), Ready::Start(id)) => {
                    scheduled.committed && scheduled.id == id
                }
                (State::Waiting(waiting), _) => {
                    ready.wait_ids() == Some((waiting.id, waiting.suspension.suspension))
                }
                _ => false,
            };
            Ok(current && !registry.fail_disconnected(None))
        })
        .expect("scenario runtime installed");
        if !valid {
            return false;
        }
        if matches!(ready, Ready::Measure { .. }) {
            return self.measure(engine, ready, now);
        }
        let measurement = with_registry(|registry| Ok(registry.latest(ready).is_some()))
            .expect("scenario runtime installed");
        if measurement {
            return self.resume_measurement(engine, ready, now);
        }
        self.dispatch(engine, ready, now, SteelVal::Void)
    }

    fn call_in_scope<T>(&self, call: impl FnOnce() -> T) -> (T, Option<String>) {
        let scope = with_registry(|registry| {
            Ok(match registry.scope {
                ScenarioScope::Independent => None,
                ScenarioScope::Connected(id) => Some((registry.source().clone(), id)),
            })
        })
        .expect("scenario runtime installed");
        match scope {
            Some((source, id)) => source.with_connected_session(id, call),
            None => (call(), None),
        }
    }

    fn measure(&self, engine: &mut Engine, ready: Ready, now: Instant) -> bool {
        let Some((observation, predicate)) = with_registry(|registry| {
            let Some(latest) = registry.latest(ready) else {
                return Ok(None);
            };
            if latest.outcome.is_some() {
                return Ok(None);
            }
            let observation = latest.inspect(registry.source(), now);
            let predicate = if let Observation::Test { sequence, .. } = observation {
                let latest = registry.latest_mut(ready).expect("same measurement wait");
                latest.last_checked = Some(sequence);
                Some(Rc::clone(&latest.predicate))
            } else {
                None
            };
            Ok(Some((observation, predicate)))
        })
        .expect("scenario runtime installed") else {
            return false;
        };
        let outcome = match observation {
            Observation::Pending => return false,
            Observation::Error(error) => Some(Err(error)),
            Observation::Test { sequence, value } => {
                let predicate = predicate.expect("predicate check is rooted");
                with_registry(|registry| {
                    registry.in_predicate = true;
                    Ok(())
                })
                .expect("scenario runtime installed");
                let (result, uncertain) = self.call_in_scope(|| {
                    engine.call_function_with_args(
                        self.predicate.value().clone(),
                        vec![predicate.value().clone(), scalar(value)],
                    )
                });
                let result = match result {
                    Ok(SteelVal::BoolV(result)) => Ok(result),
                    Ok(_) => Err("predicate must return a Boolean".into()),
                    Err(error) => Err(format!("predicate failed: {error}")),
                };
                with_registry(|registry| {
                    registry.in_predicate = false;
                    if registry.finish_call(uncertain, result.as_ref().err().map(String::as_str)) {
                        return Ok(None);
                    }
                    Ok(registry.latest(ready).and_then(|latest| {
                        latest.confirm(registry.source(), sequence, value, result, Instant::now())
                    }))
                })
                .expect("scenario runtime installed")
            }
        };
        with_registry(|registry| {
            if let Some(latest) = registry.latest_mut(ready) {
                latest.outcome = outcome;
            }
            Ok(())
        })
        .expect("scenario runtime installed");
        true
    }

    fn resume_measurement(&self, engine: &mut Engine, ready: Ready, now: Instant) -> bool {
        let outcome = with_registry(|registry| {
            let latest = registry.latest_mut(ready).expect("measurement waiting");
            let outcome = latest.outcome.take();
            let latest = registry.latest(ready).expect("same measurement wait");
            Ok(outcome.and_then(|outcome| match outcome {
                // Interactive work may run between the predicate and resume.
                Ok((sequence, value)) => {
                    latest.confirm(registry.source(), sequence, value, Ok(true), now)
                }
                Err(error) => Some(Err(error)),
            }))
        })
        .expect("scenario runtime installed");
        let Some(outcome) = outcome else {
            return false;
        };
        let packet = match outcome {
            Ok((_, value)) => [SteelVal::BoolV(true), scalar(value)],
            Err(error) => [SteelVal::BoolV(false), SteelVal::StringV(error.into())],
        };
        self.dispatch(
            engine,
            ready,
            now,
            SteelVal::ListV(packet.into_iter().collect()),
        )
    }

    fn dispatch(&self, engine: &mut Engine, ready: Ready, now: Instant, value: SteelVal) -> bool {
        let Some(root) = with_registry(|registry| Ok(registry.take_ready(ready, now)))
            .expect("scenario runtime installed")
        else {
            return false;
        };
        let target = root.value().clone();
        let (dispatcher, args) = match ready {
            Ready::Start(id) => (&self.dispatch, vec![target, integer(id)]),
            Ready::Resume { .. } => (&self.resume, vec![target, value]),
            Ready::Measure { .. } => unreachable!("a predicate cannot dispatch a continuation"),
        };
        // The consumed root stays live throughout this call, including errors.
        let (result, uncertain) =
            self.call_in_scope(|| engine.call_function_with_args(dispatcher.value().clone(), args));
        let error = result.as_ref().err().map(ToString::to_string);
        if with_registry(|registry| Ok(registry.finish_call(uncertain, error.as_deref())))
            .expect("scenario runtime installed")
        {
            return true;
        }
        let State::Running(running) =
            with_registry(|registry| Ok(std::mem::take(&mut registry.state)))
                .expect("scenario runtime installed")
        else {
            unreachable!("only the dispatcher can finish a running scenario")
        };
        // A VM error may bypass the Scheme exit. Release that root on every path.
        drop(running.exit);
        let state = match result {
            Ok(SteelVal::ListV(values)) if values.len() == 2 => match (&values[0], running.slice) {
                (SteelVal::BoolV(true), Slice::Executing) => {
                    State::Completed(running.id, bounded_text(&results::format(&values[1])))
                }
                (SteelVal::BoolV(false), Slice::Yielding(suspension)) => State::Waiting(Waiting {
                    id: running.id,
                    suspension,
                    continuation: values[1].as_rooted(),
                }),
                _ => State::Failed(running.id, "Unexpected scenario dispatcher exit".into()),
            },
            Ok(_) => State::Failed(running.id, "Unexpected scenario dispatcher result".into()),
            Err(_) => State::Failed(running.id, bounded_text(&error.expect("VM error text"))),
        };
        with_registry(|registry| {
            registry.set_state(state);
            Ok(())
        })
        .expect("scenario runtime installed");
        true
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = cancel();
        REGISTRY.with(|slot| drop(slot.take()));
    }
}

impl Registry {
    fn snapshot(&self) -> ScenarioSnapshot {
        let (id, state) = match &self.state {
            State::Idle => (None, ScenarioState::Idle),
            State::Scheduled(s) => (Some(s.id), ScenarioState::Scheduled),
            State::Running(r) => (Some(r.id), ScenarioState::Running),
            State::Waiting(w) => {
                let wait = match &w.suspension.condition {
                    WaitCondition::Timer(deadline) => ScenarioWait::Timer(*deadline),
                    WaitCondition::Latest(latest) => ScenarioWait::Measurement {
                        key: latest.key.clone(),
                        deadline: latest.deadline,
                    },
                };
                (Some(w.id), ScenarioState::Waiting(wait))
            }
            State::Completed(id, result) => {
                (Some(*id), ScenarioState::Completed(result.as_str().into()))
            }
            State::Failed(id, error) => (Some(*id), ScenarioState::Failed(error.as_str().into())),
            State::Cancelled(id) => (Some(*id), ScenarioState::Cancelled),
        };
        ScenarioSnapshot {
            id,
            state,
            started_at: self.started_at,
            finished_at: self.finished_at,
        }
    }

    fn set_state(&mut self, state: State) {
        self.finished_at = matches!(
            state,
            State::Completed(..) | State::Failed(..) | State::Cancelled(..)
        )
        .then(Instant::now);
        if self.finished_at.is_some() {
            self.scope = ScenarioScope::Independent;
            self.uncertain = None;
        }
        self.state = state;
        self.control.publish(self.snapshot());
    }

    fn cancel(&mut self, target: Option<u64>) -> bool {
        let id = match &self.state {
            State::Scheduled(scheduled) => scheduled.id,
            State::Waiting(waiting) => waiting.id,
            _ => return false,
        };
        if target.is_some_and(|target| target != id) {
            return false;
        }
        self.set_state(State::Cancelled(id));
        true
    }

    fn source(&self) -> &ControlSender {
        self.measurements
            .as_ref()
            .expect("registered measurement wait or connected scenario")
    }

    fn check_connection(&self) -> Result<(), String> {
        match self.scope {
            ScenarioScope::Independent => Ok(()),
            ScenarioScope::Connected(id) => self.source().check_connected_session(id),
        }
    }

    fn fail_disconnected(&mut self, detail: Option<&str>) -> bool {
        let id = match &self.state {
            State::Scheduled(s) => s.id,
            State::Running(r) => r.id,
            State::Waiting(w) => w.id,
            _ => return false,
        };
        let Err(error) = self.check_connection() else {
            return false;
        };
        let loss = format!("Connected scenario lost its session: {error}");
        let error = match self.uncertain.as_deref().or(detail) {
            Some(detail) => format!("{detail}\n{loss}"),
            None => loss,
        };
        self.set_state(State::Failed(id, bounded_text(&error)));
        true
    }

    fn finish_call(&mut self, uncertain: Option<String>, detail: Option<&str>) -> bool {
        // A measurement predicate can cancel its scenario before returning.
        if !matches!(self.state, State::Running(_) | State::Waiting(_)) {
            return false;
        }
        if self.uncertain.is_none() {
            self.uncertain = uncertain;
        }
        self.fail_disconnected(detail)
    }

    fn latest(&self, ready: Ready) -> Option<&Latest> {
        let State::Waiting(waiting) = &self.state else {
            return None;
        };
        let WaitCondition::Latest(latest) = &waiting.suspension.condition else {
            return None;
        };
        (ready.wait_ids() == Some((waiting.id, waiting.suspension.suspension))).then_some(latest)
    }

    fn latest_mut(&mut self, ready: Ready) -> Option<&mut Latest> {
        let State::Waiting(waiting) = &mut self.state else {
            return None;
        };
        let WaitCondition::Latest(latest) = &mut waiting.suspension.condition else {
            return None;
        };
        (ready.wait_ids() == Some((waiting.id, waiting.suspension.suspension))).then_some(latest)
    }

    fn next(&self, now: Instant) -> Next {
        match &self.state {
            State::Scheduled(scheduled) if scheduled.committed => {
                Next::Ready(Ready::Start(scheduled.id))
            }
            State::Waiting(w) => match &w.suspension.condition {
                WaitCondition::Timer(deadline) if now >= *deadline => Next::Ready(Ready::Resume {
                    scenario: w.id,
                    suspension: w.suspension.suspension,
                }),
                WaitCondition::Timer(deadline) => Next::Timer(*deadline),
                WaitCondition::Latest(latest) => {
                    if latest.outcome.is_some() {
                        Next::Ready(Ready::Resume {
                            scenario: w.id,
                            suspension: w.suspension.suspension,
                        })
                    } else if matches!(latest.inspect(self.source(), now), Observation::Pending) {
                        Next::Timer(latest.deadline)
                    } else {
                        Next::Ready(Ready::Measure {
                            scenario: w.id,
                            suspension: w.suspension.suspension,
                        })
                    }
                }
            },
            _ => Next::Idle,
        }
    }

    fn take_ready(&mut self, ready: Ready, now: Instant) -> Option<RootedSteelVal> {
        if self.latest(ready).is_none() && self.next(now) != Next::Ready(ready) {
            return None;
        }
        let id = match ready {
            Ready::Start(id) | Ready::Resume { scenario: id, .. } => id,
            Ready::Measure { .. } => unreachable!("a predicate cannot dispatch a continuation"),
        };
        if !self.control.begin_slice(ScenarioSnapshot {
            id: Some(id),
            state: ScenarioState::Running,
            started_at: self.started_at,
            finished_at: None,
        }) {
            self.cancel(Some(id));
            return None;
        }
        if self.fail_disconnected(None) {
            return None;
        }
        let (root, slice) = match std::mem::take(&mut self.state) {
            State::Scheduled(scheduled) => (scheduled.thunk, Slice::Executing),
            State::Waiting(waiting) => (waiting.continuation, Slice::Entering),
            _ => unreachable!("only a scheduled start or a due timer can be dispatched"),
        };
        self.state = State::Running(Running {
            id,
            slice,
            exit: None,
            exit_installed: false,
        });
        Some(root)
    }
}

fn with_registry<T>(f: impl FnOnce(&mut Registry) -> Result<T, String>) -> Result<T, String> {
    REGISTRY.with(|slot| {
        f(slot
            .borrow_mut()
            .as_mut()
            .ok_or("Scenario runtime unavailable")?)
    })
}

fn allocate(last: &mut u64, what: &str) -> Result<u64, String> {
    *last = last
        .checked_add(1)
        .ok_or_else(|| format!("{what} IDs exhausted"))?;
    Ok(*last)
}

fn accepts_arity(procedure: &SteelVal, count: usize) -> bool {
    let builtin = match procedure {
        SteelVal::Closure(closure) => {
            return if closure.is_multi_arity() {
                count >= closure.arity().saturating_sub(1)
            } else {
                count == closure.arity()
            };
        }
        SteelVal::BoxedFunction(function) => {
            return function
                .get_arity()
                .is_none_or(|arity| arity as usize == count);
        }
        SteelVal::FuncV(function) => BuiltInFunctionType::Reference(*function),
        SteelVal::MutFunc(function) => BuiltInFunctionType::Mutable(*function),
        SteelVal::BuiltIn(function) => BuiltInFunctionType::Context(*function),
        // Scheme's procedure? already checked callable structs. Steel doesn't
        // expose their callable targets through its public Rust API.
        _ => return true,
    };
    get_function_metadata(builtin).is_none_or(|metadata| match metadata.arity {
        Arity::Exact(n) => count == n,
        Arity::AtLeast(n) => count >= n,
        Arity::AtMost(n) => count <= n,
        Arity::Range(min, max) => (min..=max).contains(&count),
    })
}

fn schedule(thunk: SteelVal) -> Result<SteelVal, String> {
    schedule_in_scope(thunk, false)
}

fn schedule_connected(thunk: SteelVal) -> Result<SteelVal, String> {
    schedule_in_scope(thunk, true)
}

fn schedule_in_scope(thunk: SteelVal, connected: bool) -> Result<SteelVal, String> {
    let name = if connected {
        "scenario/start-connected!"
    } else {
        "scenario/start!"
    };
    if !accepts_arity(&thunk, 0) {
        return Err(format!(
            "{name} expects a procedure callable with zero arguments"
        ));
    }
    with_registry(|registry| {
        if registry.in_predicate {
            return Err("Cannot start a scenario inside a measurement predicate".into());
        }
        if matches!(
            registry.state,
            State::Scheduled(_) | State::Running(_) | State::Waiting(_)
        ) {
            return Err("A scenario is already active".into());
        }
        let scope = if connected {
            let source = registry
                .measurements
                .as_ref()
                .ok_or("client session unavailable")?;
            ScenarioScope::Connected(
                source
                    .connected_session()
                    .map_err(|error| format!("{name}: {error}"))?,
            )
        } else {
            ScenarioScope::Independent
        };
        let id = allocate(&mut registry.last_scenario, "Scenario")?;
        registry.scope = scope;
        registry.uncertain = None;
        registry.started_at = Some(Instant::now());
        registry.set_state(State::Scheduled(Scheduled {
            id,
            thunk: thunk.as_rooted(),
            committed: false,
        }));
        Ok(integer(id))
    })
}

fn cancel() -> Result<bool, String> {
    with_registry(|registry| Ok(registry.cancel(None)))
}

fn integer(id: u64) -> SteelVal {
    isize::try_from(id)
        .map(SteelVal::IntV)
        .unwrap_or_else(|_| SteelVal::BigNum(steel::gc::Gc::new(id.into())))
}

fn status() -> Result<SteelVal, String> {
    with_registry(|registry| {
        let (snapshot, _) = registry.control.view();
        let (wait, key, result, error) = match &snapshot.state {
            ScenarioState::Waiting(ScenarioWait::Timer(_)) => (Some("timer"), None, None, None),
            ScenarioState::Waiting(ScenarioWait::Measurement { key, .. }) => {
                (Some("measurement"), Some(key.as_str()), None, None)
            }
            ScenarioState::Completed(result) => (None, None, Some(result.as_ref()), None),
            ScenarioState::Failed(error) => (None, None, None, Some(error.as_ref())),
            _ => (None, None, None, None),
        };
        let list = |values: Vec<_>| SteelVal::ListV(values.into_iter().collect());
        let absent = || list(vec![]);
        let text = |value: &str| SteelVal::StringV(value.to_owned().into());
        Ok(list(
            [
                ("id", snapshot.id.map(integer).unwrap_or_else(absent)),
                ("state", text(&snapshot.state.label().to_ascii_lowercase())),
                ("wait_kind", wait.map(text).unwrap_or_else(absent)),
                ("wait_key", key.map(text).unwrap_or_else(absent)),
                ("result", result.map(text).unwrap_or_else(absent)),
                ("error", error.map(text).unwrap_or_else(absent)),
            ]
            .into_iter()
            .map(|(key, value)| list(vec![text(key), value]))
            .collect(),
        ))
    })
}

fn install_exit(exit: SteelVal) -> Result<(), String> {
    with_registry(|registry| match &mut registry.state {
        State::Running(running) if !running.exit_installed => {
            running.exit = Some(exit.as_rooted());
            running.exit_installed = true;
            Ok(())
        }
        _ => Err("Invalid scenario dispatcher entry".into()),
    })
}

fn take_exit() -> Result<SteelVal, String> {
    with_registry(|registry| {
        let State::Running(running) = &mut registry.state else {
            return Err("No scenario dispatcher is running".into());
        };
        running
            .exit
            .take()
            .map(|root| root.value().clone())
            .ok_or_else(|| "The scenario dispatcher exit has already been consumed".into())
    })
}

fn prepare_wait(milliseconds: SteelVal) -> Result<(), String> {
    with_registry(|registry| {
        registry.check_wait("scenario/sleep!")?;
        let milliseconds = duration(milliseconds)
            .ok_or("scenario/sleep! expects a nonnegative integer in the u64 range")?;
        let deadline = Instant::now()
            .checked_add(milliseconds)
            .ok_or("Scenario timer deadline overflow")?;
        registry.stage(WaitCondition::Timer(deadline))
    })
}

fn duration(milliseconds: SteelVal) -> Option<Duration> {
    exact_u64(milliseconds).map(Duration::from_millis)
}

fn prepare_measurement(
    key: SteelVal,
    predicate: SteelVal,
    max_age: SteelVal,
    timeout: SteelVal,
) -> Result<(), String> {
    with_registry(|registry| {
        registry.check_wait("scenario/wait-until!")?;
        let SteelVal::StringV(key) = key else {
            return Err("scenario/wait-until! expects a nonempty string key".into());
        };
        let key = key.as_str();
        if key.is_empty() {
            return Err("scenario/wait-until! expects a nonempty string key".into());
        }
        let invalid = |reason| format!("Waiting for {key:?}: {reason}");
        if !accepts_arity(&predicate, 1) {
            return Err(invalid("predicate must be callable with one argument"));
        }
        let max_age = duration(max_age)
            .filter(|age| !age.is_zero())
            .ok_or_else(|| invalid("max-age-ms must be a positive integer in the u64 range"))?;
        let timeout = duration(timeout)
            .ok_or_else(|| invalid("timeout-ms must be a nonnegative integer in the u64 range"))?;
        let source = registry
            .measurements
            .as_ref()
            .ok_or_else(|| invalid("measurement source unavailable"))?;
        let latest = Latest::register(
            source,
            key.to_owned(),
            predicate.as_rooted(),
            max_age,
            timeout,
        )?;
        registry.stage(WaitCondition::Latest(latest))
    })
}

impl Registry {
    fn check_wait(&self, name: &str) -> Result<(), String> {
        if self.in_predicate {
            return Err(format!(
                "{name} is unavailable inside a measurement predicate"
            ));
        }
        let State::Running(running) = &self.state else {
            return Err(format!("{name} requires a running scenario"));
        };
        if !matches!(running.slice, Slice::Executing) || running.exit.is_none() {
            return Err(format!(
                "{name} is unavailable during continuation transfer"
            ));
        }
        Ok(())
    }

    fn stage(&mut self, condition: WaitCondition) -> Result<(), String> {
        let State::Running(running) = &mut self.state else {
            unreachable!("checked scenario wait");
        };
        let suspension = allocate(&mut self.last_suspension, "Suspension")?;
        running.slice = Slice::Yielding(Suspension {
            suspension,
            condition,
        });
        Ok(())
    }
}

fn entered() -> Result<(), String> {
    with_registry(|registry| {
        registry.check_connection()?;
        match &mut registry.state {
            State::Running(running) if matches!(running.slice, Slice::Entering) => {
                running.slice = Slice::Executing;
                Ok(())
            }
            _ => Err("Unexpected scenario continuation entry".into()),
        }
    })
}

fn check_scope(id: SteelVal) -> Result<(), String> {
    with_registry(|registry| {
        // A standard Steel continuation runs winders before restoring its
        // stack. Reject entry from REPL, a callback, or a different scenario.
        if matches!(&registry.state, State::Running(running) if integer(running.id) == id) {
            Ok(())
        } else {
            Err("Cannot enter a scenario through a continuation outside its dispatch".into())
        }
    })
}
