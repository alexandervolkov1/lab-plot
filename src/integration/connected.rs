use std::cell::RefCell;

use super::{Bridge, ClientSender, ClientState, ControlSender, Phase, lock};

/// Opaque identity of a client session within its Integration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionId(u64);

struct Execution {
    sender: ControlSender,
    connection: ConnectionId,
    uncertain: Option<String>,
}

thread_local! {
    // Installed around a connected scenario's VM call, including its winders
    // and nested procedures. Interactive Engine calls run outside this scope.
    static EXECUTION: RefCell<Option<Execution>> = const { RefCell::new(None) };
}

struct RestoreExecution(Option<Execution>);

impl Drop for RestoreExecution {
    fn drop(&mut self) {
        EXECUTION.with(|scope| drop(scope.replace(self.0.take())));
    }
}

impl Bridge {
    fn check_session(&self, expected: ConnectionId) -> Result<(), String> {
        if self.connection != expected.0 {
            return Err("client session changed".into());
        }
        if !self.closing && self.phase == Phase::Ready {
            match self.sender.as_ref().map(ClientSender::state) {
                Some(ClientState::Ready) => return Ok(()),
                Some(ClientState::Stopped(reason)) => {
                    return Err(format!("client session stopped ({reason:?})"));
                }
                _ => {}
            }
        }
        Err("client session is not Ready".into())
    }
}

impl ControlSender {
    /// Capture the current session while both the bridge and live client are Ready.
    pub fn connected_session(&self) -> Result<ConnectionId, String> {
        let bridge = lock(&self.shared);
        let id = ConnectionId(bridge.connection);
        bridge.check_session(id)?;
        Ok(id)
    }

    pub fn check_connected_session(&self, expected: ConnectionId) -> Result<(), String> {
        lock(&self.shared).check_session(expected)
    }

    /// Run one synchronous Engine call with guarded network admission.
    /// The second result preserves any uncertain mutation observed in this call.
    pub fn with_connected_session<T>(
        &self,
        connection: ConnectionId,
        call: impl FnOnce() -> T,
    ) -> (T, Option<String>) {
        let previous = EXECUTION.with(|scope| {
            scope.replace(Some(Execution {
                sender: self.clone(),
                connection,
                uncertain: None,
            }))
        });
        let _restore = RestoreExecution(previous);
        let result = call();
        let uncertain = EXECUTION.with(|scope| {
            scope
                .borrow_mut()
                .as_mut()
                .and_then(|run| run.uncertain.take())
        });
        (result, uncertain)
    }

    /// Called only with the admission lock held, before selecting a ClientSender.
    pub(super) fn check_scenario_admission(&self, bridge: &Bridge) -> Result<bool, String> {
        EXECUTION.with(|scope| {
            let scope = scope.borrow();
            let Some(run) = &*scope else {
                return Ok(false);
            };
            if !std::sync::Arc::ptr_eq(&self.shared, &run.sender.shared) {
                return Err("NotSent: connected scenario cannot use another client".into());
            }
            bridge
                .check_session(run.connection)
                .map_err(|error| format!("NotSent: connected scenario: {error}"))?;
            Ok(true)
        })
    }
}

pub(super) fn reject_connection_change() -> Result<(), String> {
    if EXECUTION.with(|scope| scope.borrow().is_some()) {
        return Err("NotSent: a connected scenario cannot change its client connection".into());
    }
    Ok(())
}

pub(super) fn remember_uncertain(error: &str) {
    EXECUTION.with(|scope| {
        if let Some(run) = scope.borrow_mut().as_mut()
            && run.uncertain.is_none()
        {
            run.uncertain = Some(error.to_owned());
        }
    });
}
