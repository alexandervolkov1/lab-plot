use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(crate) enum ScenarioWait {
    Timer(Instant),
    Measurement { key: String, deadline: Instant },
}

#[derive(Debug, Default)]
pub(crate) enum ScenarioState {
    #[default]
    Idle,
    Scheduled,
    Running,
    Waiting(ScenarioWait),
    Completed(Arc<str>),
    Failed(Arc<str>),
    Cancelled,
}

impl ScenarioState {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Scheduled => "Scheduled",
            Self::Running => "Running",
            Self::Waiting(_) => "Waiting",
            Self::Completed(_) => "Completed",
            Self::Failed(_) => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    pub(crate) fn active(&self) -> bool {
        matches!(self, Self::Scheduled | Self::Running | Self::Waiting(_))
    }
}

#[derive(Debug, Default)]
pub(crate) struct ScenarioSnapshot {
    pub(crate) id: Option<u64>,
    pub(crate) state: ScenarioState,
    pub(crate) started_at: Option<Instant>,
    pub(crate) finished_at: Option<Instant>,
}

impl ScenarioSnapshot {
    pub(crate) fn elapsed(&self, now: Instant) -> Option<Duration> {
        self.started_at.map(|start| {
            self.finished_at
                .unwrap_or(now)
                .saturating_duration_since(start)
        })
    }
}

#[derive(Default)]
struct Shared {
    snapshot: Arc<ScenarioSnapshot>,
    cancel: Option<u64>,
}

#[derive(Clone, Default)]
pub(super) struct ScenarioControl(Arc<Mutex<Shared>>);

impl ScenarioControl {
    pub(super) fn view(&self) -> (Arc<ScenarioSnapshot>, bool) {
        let shared = self.0.lock().unwrap();
        (shared.snapshot.clone(), shared.cancel.is_some())
    }

    pub(super) fn request_cancel(&self, id: u64) -> bool {
        let mut shared = self.0.lock().unwrap();
        if shared.snapshot.id != Some(id)
            || !shared.snapshot.state.active()
            || shared.cancel.is_some()
        {
            return false;
        }
        shared.cancel = Some(id);
        true
    }

    pub(super) fn pending_cancel(&self) -> Option<u64> {
        self.0.lock().unwrap().cancel
    }

    pub(super) fn publish(&self, snapshot: ScenarioSnapshot) {
        let mut shared = self.0.lock().unwrap();
        if !snapshot.state.active() || shared.cancel != snapshot.id {
            shared.cancel = None;
        }
        shared.snapshot = Arc::new(snapshot);
    }

    /// Arbitrate cancellation and entry into a slice under the same lock.
    pub(super) fn begin_slice(&self, snapshot: ScenarioSnapshot) -> bool {
        let mut shared = self.0.lock().unwrap();
        if shared.cancel == snapshot.id {
            return false;
        }
        shared.snapshot = Arc::new(snapshot);
        true
    }
}
