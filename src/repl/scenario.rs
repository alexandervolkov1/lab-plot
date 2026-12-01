use std::{
    cell::RefCell,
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

use super::{bounded_text, results};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ready {
    Start(u64),
    Resume { scenario: u64, suspension: u64 },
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

struct Timer {
    suspension: u64,
    deadline: Instant,
}

struct Waiting {
    id: u64,
    timer: Timer,
    continuation: RootedSteelVal,
}

enum Slice {
    Entering,
    Executing,
    Yielding(Timer),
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

#[derive(Default)]
struct Registry {
    state: State,
    last_scenario: u64,
    last_suspension: u64,
}

thread_local! {
    // Like SteelCallbacks, all registry access takes place on the Engine thread.
    static REGISTRY: RefCell<Option<Registry>> = const { RefCell::new(None) };
}

pub(super) struct Runtime {
    dispatch: RootedSteelVal,
    resume: RootedSteelVal,
}

impl Runtime {
    pub(super) fn new(engine: &mut Engine) -> Self {
        let mut native = BuiltInModule::new("scenario-runtime");
        native
            .register_fn("schedule!", schedule)
            .register_fn("install-exit!", install_exit)
            .register_fn("take-exit!", take_exit)
            .register_fn("prepare-wait!", prepare_wait)
            .register_fn("entered!", entered)
            .register_fn("check-scope!", check_scope);
        let args = [
            "schedule!",
            "install-exit!",
            "take-exit!",
            "prepare-wait!",
            "entered!",
            "check-scope!",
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
        };
        engine.register_value("scenario/start!", procedures[2].clone());
        engine.register_value("scenario/sleep!", procedures[3].clone());
        engine.register_fn("scenario/status", status);
        engine.register_fn("scenario/cancel!", cancel);
        REGISTRY.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some(Registry::default());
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
                    registry.state = State::Cancelled(scheduled.id);
                }
            }
            Ok(())
        })
        .expect("scenario runtime installed");
    }

    pub(super) fn next(&self, now: Instant) -> Next {
        with_registry(|registry| Ok(registry.next(now))).expect("scenario runtime installed")
    }

    pub(super) fn run(&self, engine: &mut Engine, ready: Ready, now: Instant) -> bool {
        let Some(root) = with_registry(|registry| Ok(registry.take_ready(ready, now)))
            .expect("scenario runtime installed")
        else {
            return false;
        };
        let target = root.value().clone();
        let (dispatcher, args) = match ready {
            Ready::Start(id) => (&self.dispatch, vec![target, integer(id)]),
            Ready::Resume { .. } => (&self.resume, vec![target]),
        };
        // The consumed root stays live throughout this call, including errors.
        let result = engine.call_function_with_args(dispatcher.value().clone(), args);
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
                (SteelVal::BoolV(false), Slice::Yielding(timer)) => State::Waiting(Waiting {
                    id: running.id,
                    timer,
                    continuation: values[1].as_rooted(),
                }),
                _ => State::Failed(running.id, "Unexpected scenario dispatcher exit".into()),
            },
            Ok(_) => State::Failed(running.id, "Unexpected scenario dispatcher result".into()),
            Err(error) => State::Failed(running.id, bounded_text(&error.to_string())),
        };
        with_registry(|registry| {
            registry.state = state;
            Ok(())
        })
        .expect("scenario runtime installed");
        true
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        REGISTRY.with(|slot| drop(slot.take()));
    }
}

impl Registry {
    fn next(&self, now: Instant) -> Next {
        match &self.state {
            State::Scheduled(scheduled) if scheduled.committed => {
                Next::Ready(Ready::Start(scheduled.id))
            }
            State::Waiting(waiting) if now >= waiting.timer.deadline => {
                Next::Ready(Ready::Resume {
                    scenario: waiting.id,
                    suspension: waiting.timer.suspension,
                })
            }
            State::Waiting(waiting) => Next::Timer(waiting.timer.deadline),
            _ => Next::Idle,
        }
    }

    fn take_ready(&mut self, ready: Ready, now: Instant) -> Option<RootedSteelVal> {
        if self.next(now) != Next::Ready(ready) {
            return None;
        }
        let (id, root, slice) = match std::mem::take(&mut self.state) {
            State::Scheduled(scheduled) => (scheduled.id, scheduled.thunk, Slice::Executing),
            State::Waiting(waiting) => (waiting.id, waiting.continuation, Slice::Entering),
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

fn accepts_zero(procedure: &SteelVal) -> bool {
    let builtin = match procedure {
        SteelVal::Closure(closure) => {
            return closure.arity() == usize::from(closure.is_multi_arity());
        }
        SteelVal::BoxedFunction(function) => {
            return function.get_arity().is_none_or(|arity| arity == 0);
        }
        SteelVal::FuncV(function) => BuiltInFunctionType::Reference(*function),
        SteelVal::MutFunc(function) => BuiltInFunctionType::Mutable(*function),
        SteelVal::BuiltIn(function) => BuiltInFunctionType::Context(*function),
        // Scheme's procedure? already checked callable structs. Steel doesn't
        // expose their callable targets through its public Rust API.
        _ => return true,
    };
    get_function_metadata(builtin).is_none_or(|metadata| {
        matches!(
            metadata.arity,
            Arity::Exact(0) | Arity::AtLeast(0) | Arity::AtMost(_) | Arity::Range(0, _)
        )
    })
}

fn schedule(thunk: SteelVal) -> Result<SteelVal, String> {
    if !accepts_zero(&thunk) {
        return Err("scenario/start! expects a procedure callable with zero arguments".into());
    }
    with_registry(|registry| {
        if matches!(
            registry.state,
            State::Scheduled(_) | State::Running(_) | State::Waiting(_)
        ) {
            return Err("A scenario is already active".into());
        }
        let id = allocate(&mut registry.last_scenario, "Scenario")?;
        registry.state = State::Scheduled(Scheduled {
            id,
            thunk: thunk.as_rooted(),
            committed: false,
        });
        Ok(integer(id))
    })
}

fn cancel() -> Result<bool, String> {
    with_registry(|registry| {
        let id = match &registry.state {
            State::Scheduled(scheduled) => scheduled.id,
            State::Waiting(waiting) => waiting.id,
            _ => return Ok(false),
        };
        registry.state = State::Cancelled(id);
        Ok(true)
    })
}

fn integer(id: u64) -> SteelVal {
    isize::try_from(id)
        .map(SteelVal::IntV)
        .unwrap_or_else(|_| SteelVal::BigNum(steel::gc::Gc::new(id.into())))
}

fn status() -> Result<SteelVal, String> {
    with_registry(|registry| {
        let (id, state, wait, result, error) = match &registry.state {
            State::Idle => (None, "idle", None, None, None),
            State::Scheduled(s) => (Some(s.id), "scheduled", None, None, None),
            State::Running(r) => (Some(r.id), "running", None, None, None),
            State::Waiting(w) => (Some(w.id), "waiting", Some("timer"), None, None),
            State::Completed(id, result) => {
                (Some(*id), "completed", None, Some(result.as_str()), None)
            }
            State::Failed(id, error) => (Some(*id), "failed", None, None, Some(error.as_str())),
            State::Cancelled(id) => (Some(*id), "cancelled", None, None, None),
        };
        let list = |values: Vec<_>| SteelVal::ListV(values.into_iter().collect());
        let absent = || list(vec![]);
        let text = |value: &str| SteelVal::StringV(value.to_owned().into());
        Ok(list(
            [
                ("id", id.map(integer).unwrap_or_else(absent)),
                ("state", text(state)),
                ("wait_kind", wait.map(text).unwrap_or_else(absent)),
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
        let State::Running(running) = &mut registry.state else {
            return Err("scenario/sleep! requires a running scenario".into());
        };
        if !matches!(running.slice, Slice::Executing) || running.exit.is_none() {
            return Err("scenario/sleep! is unavailable during continuation transfer".into());
        }
        let milliseconds = match milliseconds {
            SteelVal::IntV(number) => u64::try_from(number).ok(),
            SteelVal::BigNum(number) => number.to_string().parse().ok(),
            _ => None,
        }
        .ok_or("scenario/sleep! expects a nonnegative integer in the u64 range")?;
        let deadline = Instant::now()
            .checked_add(Duration::from_millis(milliseconds))
            .ok_or("Scenario timer deadline overflow")?;
        let suspension = allocate(&mut registry.last_suspension, "Suspension")?;
        running.slice = Slice::Yielding(Timer {
            suspension,
            deadline,
        });
        Ok(())
    })
}

fn entered() -> Result<(), String> {
    with_registry(|registry| match &mut registry.state {
        State::Running(running) if matches!(running.slice, Slice::Entering) => {
            running.slice = Slice::Executing;
            Ok(())
        }
        _ => Err("Unexpected scenario continuation entry".into()),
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
