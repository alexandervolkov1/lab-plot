use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    time::Instant,
};

use lab_plot::{
    control_panels::CallbackCompletion, integration::ControlSender, steel_callbacks::SteelCallbacks,
};
use steel::{SteelVal, steel_vm::engine::Engine};

use super::{
    EvalRequest, EvalResponse, bounded_text, evaluate, results,
    scenario::{Next, Ready, Runtime},
    scenario_control::ScenarioControl,
};

#[cfg(test)]
mod tests;

enum Work {
    Interactive(EvalRequest),
    Scenario(Ready),
}

#[derive(Default)]
struct Scheduler {
    pending: Option<EvalRequest>,
    prefer_scenario: bool,
    #[cfg(test)]
    before_sleep: Option<Box<dyn FnOnce()>>,
}

impl Scheduler {
    fn next(
        &mut self,
        requests: &Receiver<EvalRequest>,
        notifications: &Receiver<()>,
        scenario: &Runtime,
    ) -> Option<Work> {
        loop {
            if self.pending.is_none() {
                match requests.try_recv() {
                    Ok(request) => self.pending = Some(request),
                    Err(TryRecvError::Disconnected) => return None,
                    Err(TryRecvError::Empty) => (),
                }
            }
            scenario.cancel_requested();
            let next = scenario.next(Instant::now());
            if let Next::Ready(ready) = next
                && (self.pending.is_none() || self.prefer_scenario)
            {
                self.prefer_scenario = false;
                return Some(Work::Scenario(ready));
            }
            if let Some(request) = self.pending.take() {
                self.prefer_scenario = true;
                return Some(Work::Interactive(request));
            }
            #[cfg(test)]
            if let Some(hook) = self.before_sleep.take() {
                hook();
            }
            match next {
                Next::Timer(deadline) => {
                    match notifications
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(()) | Err(RecvTimeoutError::Timeout) => (),
                        Err(RecvTimeoutError::Disconnected) => return None,
                    }
                }
                Next::Idle => notifications.recv().ok()?,
                Next::Ready(_) => unreachable!("a ready scenario or request was selected"),
            };
        }
    }
}

pub(super) fn run(
    preload_scripts: Vec<PathBuf>,
    configure: impl FnOnce(&mut Engine),
    requests: Receiver<EvalRequest>,
    notifications: Receiver<()>,
    responses: Sender<EvalResponse>,
    measurements: Option<ControlSender>,
    (scenario_running, scenario_control): (&AtomicBool, ScenarioControl),
) {
    let mut engine = Engine::new();
    let callbacks = SteelCallbacks::new(&mut engine);
    let scenario = Runtime::with_control(&mut engine, measurements, scenario_control);
    configure(&mut engine);
    for (index, path) in preload_scripts.iter().enumerate() {
        let result = preload(&mut engine, path);
        let failed = result.is_err();
        scenario.evaluation_finished(!failed);
        let output = format!(
            "Preload script: {}\n{}",
            path.display(),
            result.unwrap_or_else(|e| e)
        );
        if responses
            .send(EvalResponse {
                output,
                finished: failed || index + 1 == preload_scripts.len(),
                preload_failed: failed,
                callback: None,
                callback_applied: None,
            })
            .is_err()
        {
            return;
        }
        if failed {
            break;
        }
    }
    let mut scheduler = Scheduler {
        prefer_scenario: true,
        ..Scheduler::default()
    };
    while let Some(work) = scheduler.next(&requests, &notifications, &scenario) {
        match work {
            Work::Interactive(request) => {
                let mut response = evaluate_request(&mut engine, &callbacks, &scenario, request);
                // Automatic widget values are applied by the GUI after it drains
                // panel commands. Apply that value before a later slice can
                // enqueue an explicit write to the same widget.
                let applied = if response
                    .callback
                    .as_ref()
                    .is_some_and(|c| c.value.is_some())
                    && scenario.next(Instant::now()) != Next::Idle
                {
                    let (applied, receiver) = mpsc::channel();
                    response.callback_applied = Some(applied);
                    Some(receiver)
                } else {
                    None
                };
                if responses.send(response).is_err() {
                    break;
                }
                if applied.is_some_and(|receiver| receiver.recv().is_err()) {
                    break;
                }
            }
            Work::Scenario(ready) => {
                scenario_running.store(true, Ordering::Relaxed);
                let _activity = Activity(scenario_running);
                scenario.run(&mut engine, ready, Instant::now());
            }
        }
    }
}

struct Activity<'a>(&'a AtomicBool);

impl Drop for Activity<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn preload(engine: &mut Engine, path: &Path) -> Result<String, String> {
    // Resolve paths and read files on the same worker as evaluation.
    let path = path.canonicalize().map_err(|e| format!("Error: {e}"))?;
    let source = std::fs::read_to_string(&path).map_err(|e| format!("Error: {e}"))?;
    evaluate(engine, source, Some(path))
}

fn evaluate_request(
    engine: &mut Engine,
    callbacks: &SteelCallbacks,
    scenario: &Runtime,
    request: EvalRequest,
) -> EvalResponse {
    let (output, callback) = match request {
        EvalRequest::Source { source, path } => {
            let result = evaluate(engine, source, path);
            scenario.evaluation_finished(result.is_ok());
            (result.unwrap_or_else(|e| e), None)
        }
        EvalRequest::Invoke { callback_id, args } => {
            let (feedback, value) = match callbacks.invoke(engine, callback_id, args) {
                Ok((SteelVal::Void, value)) => (Ok("ok".into()), value),
                Ok((result, value)) => (Ok(bounded_text(&results::format(&result))), value),
                Err(error) => {
                    let error = error.strip_prefix("Error: ").unwrap_or(&error);
                    (Err(bounded_text(&format!("Error: {error}"))), None)
                }
            };
            scenario.evaluation_finished(feedback.is_ok());
            let output = feedback.as_ref().unwrap_or_else(|e| e).clone();
            (
                output,
                Some(CallbackCompletion {
                    id: callback_id,
                    feedback,
                    value,
                }),
            )
        }
    };
    EvalResponse {
        output,
        finished: true,
        preload_failed: false,
        callback,
        callback_applied: None,
    }
}
