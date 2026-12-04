use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

use lab_plot::{
    control_panels::{CallbackArgs, ControlKind},
    integration::Integration,
    plots::PlotState,
    steel_api::register_ui_functions,
};
use steel::steel_vm::register_fn::RegisterFn;

use super::{super::Repl, *};

mod virtual_plant;

#[test]
fn steel_lsp_globals_match_the_application_engine() {
    use std::collections::BTreeSet;

    fn visible_names(engine: &Engine) -> BTreeSet<String> {
        engine
            .readable_globals(0)
            .into_iter()
            .map(|symbol| symbol.resolve().to_owned())
            .collect()
    }

    let integration = Integration::default();
    let sender = integration.sender();
    let mut engine = Engine::new();
    let builtins = visible_names(&engine);
    let _callbacks = SteelCallbacks::new(&mut engine);
    let _scenario = Runtime::with_measurements(&mut engine, Some(sender.clone()));
    crate::register_application_api(&mut engine, sender);
    let registered = visible_names(&engine);
    let application: BTreeSet<_> = registered
        .difference(&builtins)
        .map(String::as_str)
        .collect();
    assert_eq!(application.len(), 59);

    let mut lsp = BTreeSet::new();
    for (index, line) in include_str!("../../../steel-lsp/globals.scm")
        .lines()
        .enumerate()
    {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let name = line
            .strip_prefix("(#%register-global \"")
            .and_then(|name| name.strip_suffix("\")"))
            .filter(|name| !name.is_empty() && !name.contains('"'))
            .unwrap_or_else(|| panic!("Invalid registration on line {}: {line}", index + 1));
        assert!(lsp.insert(name), "Duplicate LSP global: {name}");
    }
    let missing: Vec<_> = application.difference(&lsp).collect();
    let obsolete: Vec<_> = lsp.difference(&application).collect();
    assert!(
        missing.is_empty() && obsolete.is_empty(),
        "Missing from globals.scm: {missing:?}\nUnregistered in the Engine: {obsolete:?}"
    );
}

const WAIT: Duration = Duration::from_secs(20);

fn finish(repl: &mut Repl) {
    let deadline = Instant::now() + WAIT;
    while repl.is_busy() {
        repl.poll();
        assert!(Instant::now() < deadline, "Steel response did not arrive");
        thread::sleep(Duration::from_millis(1));
    }
}

fn submit(repl: &mut Repl, source: &str) {
    assert!(repl.submit(source.into(), None, source), "{source}");
}

#[test]
fn gui_cancel_tracks_target_and_cooperative_boundary_without_repl_commands() {
    use super::super::scenario_control::{ScenarioState, ScenarioWait};

    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let (entered, observed) = mpsc::channel();
    let mut repl = Repl::new(Vec::new(), move |engine| {
        engine.register_fn("checkpoint", move || {
            entered.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(WAIT).unwrap();
        });
    });
    let check = |repl: &Repl, label: &str| {
        let deadline = Instant::now() + WAIT;
        loop {
            let (snapshot, pending) = repl.scenario_view();
            if snapshot.state.label() == label {
                return (snapshot, pending);
            }
            assert!(
                Instant::now() < deadline,
                "wanted {label}, got {snapshot:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    };

    assert!(check(&repl, "Idle").0.id.is_none());
    repl.input = r#"(scenario/start! (lambda () (error! "must not run"))) (checkpoint)"#.into();
    repl.execute_input();
    observed.recv_timeout(WAIT).unwrap();
    let (scheduled, _) = check(&repl, "Scheduled");
    let first = scheduled.id.unwrap();
    assert!(repl.request_scenario_cancel(first));
    assert!(check(&repl, "Scheduled").1);
    assert!(!repl.request_scenario_cancel(first));
    release.send(()).unwrap();
    finish(&mut repl);
    let (cancelled, pending) = check(&repl, "Cancelled");
    assert!(!pending);
    assert_eq!(
        cancelled.elapsed(Instant::now()),
        cancelled.elapsed(Instant::now() + WAIT)
    );
    assert_eq!(repl.history.len(), 2);
    assert_eq!(repl.command_history.commands.len(), 1);

    submit(
        &mut repl,
        r#"(scenario/start! (lambda () (checkpoint) (scenario/sleep! 60000) (error! "must not resume")))"#,
    );
    observed.recv_timeout(WAIT).unwrap();
    let running = check(&repl, "Running").0;
    let second = running.id.unwrap();
    assert_ne!(second, first);
    assert!(!repl.request_scenario_cancel(first));
    assert!(repl.request_scenario_cancel(second));
    assert!(check(&repl, "Running").1);
    release.send(()).unwrap();
    finish(&mut repl);
    assert_eq!(check(&repl, "Cancelled").0.id, Some(second));

    submit(&mut repl, "(scenario/start! (lambda () (checkpoint) 42))");
    observed.recv_timeout(WAIT).unwrap();
    let third = check(&repl, "Running").0.id.unwrap();
    assert!(repl.request_scenario_cancel(third));
    release.send(()).unwrap();
    finish(&mut repl);
    let (completed, pending) = check(&repl, "Completed");
    assert!(!pending);
    assert!(
        matches!(&completed.state, ScenarioState::Completed(result) if result.as_ref() == "42")
    );
    assert!(!repl.request_scenario_cancel(third));

    submit(
        &mut repl,
        "(scenario/start! (lambda () (scenario/sleep! 60000)))",
    );
    finish(&mut repl);
    let waiting = check(&repl, "Waiting").0;
    assert!(
        matches!(waiting.state, ScenarioState::Waiting(ScenarioWait::Timer(deadline)) if deadline > Instant::now())
    );
    assert!(repl.request_scenario_cancel(waiting.id.unwrap()));
    assert_eq!(check(&repl, "Cancelled").0.id, waiting.id);

    submit(
        &mut repl,
        r#"(scenario/start! (lambda () (error! "scenario failure")))"#,
    );
    finish(&mut repl);
    assert!(
        matches!(&check(&repl, "Failed").0.state, ScenarioState::Failed(error) if error.contains("scenario failure"))
    );

    submit(
        &mut repl,
        "(scenario/start! (lambda () (scenario/sleep! 60000)))",
    );
    finish(&mut repl);
    let waiting = check(&repl, "Waiting").0;
    repl.begin_close();
    assert_eq!(check(&repl, "Cancelled").0.id, waiting.id);
    assert!(!repl.request_scenario_cancel(waiting.id.unwrap()));
}

#[test]
fn callback_starts_scenario_and_accepted_requests_keep_their_own_results() {
    let mut connection = Integration::default();
    let sender = connection.sender();
    let (release, gate) = mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let (entered, observed) = mpsc::channel();
    let mut repl = Repl::new(Vec::new(), move |engine| {
        register_ui_functions(engine, sender);
        engine.register_fn("test-gate", move |slice: isize| {
            entered.send(slice).unwrap();
            gate.lock().unwrap().recv_timeout(WAIT).unwrap();
        });
    });
    submit(
        &mut repl,
        r#"
        (define events '())
        (define (note! value) (set! events (cons value events)))
        (define (experiment!)
          (note! 'one)
          (test-gate 1)
          (scenario/sleep! 0)
          (note! 'two)
          (test-gate 2)
          (scenario/sleep! 0)
          (note! 'three)
          (scenario/sleep! 60000)
          (note! 'unexpected))
        (ui/panel-add! "p" "Scenario")
        (ui/button-add! "p" "start" "Start" (lambda () (scenario/start! experiment!)))
        (ui/button-add! "p" "bad-start" "Bad start"
          (lambda () (scenario/start! experiment!) (error "callback failed")))
        (ui/button-add! "p" "bad" "Bad"
          (lambda () (note! 'callback) (error "independent error")))
    "#,
    );
    finish(&mut repl);
    assert!(
        !repl.last_output.starts_with("Error:"),
        "{}",
        repl.last_output
    );
    connection.update(&mut PlotState::default());
    let controls = &connection.controls.panels[0].controls;
    let start = controls[0].callback.unwrap();
    let bad_start = controls[1].callback.unwrap();
    let bad = controls[2].callback.unwrap();

    assert!(repl.invoke(bad_start, CallbackArgs::None));
    finish(&mut repl);
    let failed = repl.take_callback_completion().unwrap();
    assert_eq!(failed.id, bad_start);
    assert!(failed.feedback.unwrap_err().contains("callback failed"));
    submit(&mut repl, "(scenario/status)");
    finish(&mut repl);
    assert!(repl.last_output.contains("cancelled"));
    assert!(observed.try_recv().is_err());

    assert!(repl.invoke(start, CallbackArgs::None));
    assert_eq!(observed.recv_timeout(WAIT).unwrap(), 1);
    finish(&mut repl);
    assert!(!repl.is_busy());
    assert!(repl.scenario_running.load(Ordering::Relaxed));
    let started = repl.take_callback_completion().unwrap();
    assert_eq!(started.id, start);
    assert_eq!(started.feedback, Ok("2".into()));

    submit(&mut repl, "(let () (note! 'repl) (+ 39 3))");
    assert!(repl.is_busy());
    assert!(!repl.invoke(bad, CallbackArgs::None));
    release.send(()).unwrap();
    assert_eq!(observed.recv_timeout(WAIT).unwrap(), 2);
    finish(&mut repl);
    assert_eq!(repl.last_output, "42");
    assert!(repl.take_callback_completion().is_none());
    assert!(repl.invoke(bad, CallbackArgs::None));
    release.send(()).unwrap();
    finish(&mut repl);
    let failed = repl.take_callback_completion().unwrap();
    assert_eq!(failed.id, bad);
    assert!(failed.feedback.unwrap_err().contains("independent error"));
    submit(&mut repl, "events");
    finish(&mut repl);
    assert_eq!(repl.last_output, "(three callback two repl one)");
    submit(&mut repl, "(scenario/status)");
    finish(&mut repl);
    assert!(repl.last_output.contains("waiting"));
    assert!(!repl.scenario_running.load(Ordering::Relaxed));
}

#[test]
fn ready_timer_and_queued_work_alternate_at_slice_boundaries() {
    let mut engine = Engine::new();
    let scenario = Runtime::new(&mut engine);
    engine
        .run(r#"(scenario/start! (lambda () (let loop () (scenario/sleep! 0) (loop))))"#)
        .unwrap();
    scenario.evaluation_finished(true);
    let (send, receive) = mpsc::sync_channel(1);
    let (_wake, notifications) = mpsc::sync_channel(1);
    let source_request = |source: &str| EvalRequest::Source {
        source: source.into(),
        path: None,
    };
    let mut scheduler = Scheduler::default();
    let Some(Work::Scenario(start)) = scheduler.next(&receive, &notifications, &scenario) else {
        panic!("expected start");
    };
    scenario.run(&mut engine, start, Instant::now());

    for _ in 0..10 {
        send.send(source_request("first")).unwrap();
        assert!(
            matches!(scheduler.next(&receive, &notifications, &scenario),
            Some(Work::Interactive(EvalRequest::Source { source, .. })) if source == "first")
        );
        send.send(source_request("second")).unwrap();
        let Some(Work::Scenario(resume)) = scheduler.next(&receive, &notifications, &scenario)
        else {
            panic!("the ready timer must make progress despite the queued request");
        };
        assert!(scenario.run(&mut engine, resume, Instant::now()));
        assert!(
            matches!(scheduler.next(&receive, &notifications, &scenario),
            Some(Work::Interactive(EvalRequest::Source { source, .. })) if source == "second")
        );
        // Consume one more slice before the next contention pair.
        let Some(Work::Scenario(resume)) = scheduler.next(&receive, &notifications, &scenario)
        else {
            panic!("expected runnable timer");
        };
        scenario.run(&mut engine, resume, Instant::now());
    }
    drop(send);
    assert!(
        scheduler
            .next(&receive, &notifications, &scenario)
            .is_none()
    );
}

#[test]
fn a_wake_between_the_state_check_and_block_is_retained() {
    let mut engine = Engine::new();
    let scenario = Runtime::new(&mut engine);
    let (send, receive) = mpsc::sync_channel(1);
    let (wake, notifications) = mpsc::sync_channel(1);
    let hold = send.clone();
    let mut scheduler = Scheduler {
        before_sleep: Some(Box::new(move || {
            send.try_send(EvalRequest::Source {
                source: "work".into(),
                path: None,
            })
            .unwrap();
            wake.try_send(()).unwrap();
        })),
        ..Default::default()
    };
    assert!(
        matches!(scheduler.next(&receive, &notifications, &scenario),
        Some(Work::Interactive(EvalRequest::Source { source, .. })) if source == "work")
    );
    drop(hold);
}

#[test]
fn closing_request_channel_releases_a_worker_with_a_long_timer() {
    let (send, requests) = mpsc::sync_channel(1);
    let (wake, notifications) = mpsc::sync_channel(1);
    let (responses, receive) = mpsc::channel();
    let (exited, done) = mpsc::channel();
    let handle = thread::spawn(move || {
        run(
            Vec::new(),
            |_| {},
            requests,
            notifications,
            responses,
            None,
            (&AtomicBool::new(false), ScenarioControl::default()),
        );
        exited.send(()).unwrap();
    });
    send.send(EvalRequest::Source {
        source: "(scenario/start! (lambda () (scenario/sleep! 600000) (error \"resumed during shutdown\")))".into(),
        path: None,
    }).unwrap();
    let _ = wake.try_send(());
    assert_eq!(receive.recv_timeout(WAIT).unwrap().output, "1");
    send.send(EvalRequest::Source {
        source: "(scenario/status)".into(),
        path: None,
    })
    .unwrap();
    let _ = wake.try_send(());
    assert!(
        receive
            .recv_timeout(WAIT)
            .unwrap()
            .output
            .contains("waiting")
    );
    drop(send);
    let _ = wake.try_send(());
    done.recv_timeout(WAIT).unwrap();
    handle.join().unwrap();
    assert!(receive.try_recv().is_err());
}

#[test]
fn callback_value_is_delivered_before_a_scenario_writes_the_same_control() {
    let mut connection = Integration::default();
    let mut plots = PlotState::default();
    let sender = connection.sender();
    let mut repl = Repl::new(Vec::new(), move |engine| {
        register_ui_functions(engine, sender)
    });
    submit(
        &mut repl,
        r#"
        (ui/panel-add! "p" "Panel")
        (ui/number-add! "p" "number" "Number" 0 0 100 1
          (lambda (value)
            (scenario/start! (lambda () (ui/set-value! "p" "number" 90)))))
    "#,
    );
    finish(&mut repl);
    connection.update(&mut plots);
    let control = |connection: &Integration| match connection.controls.panels[0].controls[0].kind {
        ControlKind::Number { value, .. } => value,
        _ => panic!("expected numeric control"),
    };
    let id = connection.controls.panels[0].controls[0].callback.unwrap();
    assert!(repl.invoke(id, CallbackArgs::Number(10.0)));
    finish(&mut repl);
    assert!(repl.callback_applied.is_some());
    connection.update(&mut plots);
    assert_eq!(control(&connection), 0.0);
    connection
        .controls
        .complete(repl.take_callback_completion().unwrap());
    assert_eq!(control(&connection), 10.0);
    repl.callback_applied();
    let deadline = Instant::now() + WAIT;
    while control(&connection) != 90.0 {
        connection.update(&mut plots);
        assert!(Instant::now() < deadline, "scenario write did not arrive");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn demo_buttons_run_with_real_timers_and_report_the_local_result() {
    let mut connection = Integration::default();
    let mut plots = PlotState::default();
    let sender = connection.sender();
    let mut repl = Repl::new(Vec::new(), move |engine| {
        register_ui_functions(engine, sender)
    });
    submit(
        &mut repl,
        include_str!("../../../tests/fixtures/scenario-demo.scm"),
    );
    finish(&mut repl);
    connection.update(&mut plots);
    let controls = &connection.controls.panels[0].controls;
    let start = controls[0].callback.unwrap();
    let status = controls[1].callback.unwrap();
    let begin = Instant::now();
    assert!(repl.invoke(start, CallbackArgs::None));
    finish(&mut repl);
    assert_eq!(
        repl.take_callback_completion().unwrap().feedback,
        Ok("1".into())
    );

    let deadline = Instant::now() + WAIT;
    loop {
        assert!(repl.invoke(status, CallbackArgs::None));
        finish(&mut repl);
        let feedback = repl.take_callback_completion().unwrap().feedback.unwrap();
        if feedback.contains("\"completed\"") {
            assert!(feedback.contains("\"result\" \"15\""), "{feedback}");
            break;
        }
        assert!(Instant::now() < deadline, "{feedback}");
        thread::sleep(Duration::from_millis(15));
    }
    assert!(begin.elapsed() >= Duration::from_secs(2));
}

#[test]
fn minimized_gui_drains_measurements_during_a_connected_scenario_slice_and_wait() {
    use crate::{
        LabPlot,
        test_support::{hello, mock, read, send, until_closed},
    };
    use eframe::App;
    use lab_plot::integration::Phase;
    use serde_json::json;

    let mut app = LabPlot::new(Vec::new());
    // Warm up the Debug Engine before starting the socket fixture's deadline.
    submit(&mut app.repl, "#t");
    finish(&mut app.repl);
    let (respond, reply) = mpsc::channel();
    let (next_sample, send_sample) = mpsc::channel();
    let (address, server) = mock(move |mut reader| {
        hello(&mut reader);
        assert_eq!(
            read(&mut reader),
            json!({"id":2,"op":"subscribe","keys":["signal"]})
        );
        send(&mut reader, json!({"id":2,"status":"ok","keys":["signal"]}));
        assert_eq!(read(&mut reader), json!({"id":3,"op":"get","key":"power"}));
        let measurement = |value| {
            json!({"event":"measurement","status":"ok","key":"signal",
                                         "value":value,"unit":"V","completed_at_unix_ms":value})
        };
        send(&mut reader, measurement(1));
        reply.recv_timeout(WAIT).unwrap();
        send(
            &mut reader,
            json!({"id":3,"status":"ok","key":"power","value":12,
                                "unit":"%","completed_at_unix_ms":0}),
        );
        for id in [4, 5] {
            assert_eq!(read(&mut reader), json!({"id":id,"op":"ping"}));
            send(&mut reader, json!({"id":id,"status":"ok"}));
        }
        send_sample.recv_timeout(WAIT).unwrap();
        send(&mut reader, measurement(2));
        assert_eq!(
            read(&mut reader),
            json!({"id":6,"op":"set","key":"power","value":12})
        );
        reader
            .get_mut()
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        until_closed(&mut reader);
    });

    app.connection.sender().connect(address).unwrap();
    let ctx = eframe::egui::Context::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut input = eframe::egui::RawInput::default();
    input
        .viewports
        .get_mut(&eframe::egui::ViewportId::ROOT)
        .unwrap()
        .minimized = Some(true);
    let mut pump = |app: &mut LabPlot, done: &dyn Fn(&LabPlot) -> bool| {
        let deadline = Instant::now() + WAIT;
        while !done(app) {
            let _ = ctx.run_logic(&input, |ctx| app.logic(ctx, &mut frame));
            assert!(
                Instant::now() < deadline,
                "minimized scenario progress timed out: {:?}, {:?}",
                app.repl.scenario_view().0,
                app.connection.reason,
            );
            thread::sleep(Duration::from_millis(1));
        }
    };
    pump(&mut app, &|app| app.connection.phase() == Phase::Ready);
    submit(
        &mut app.repl,
        r#"
        (plot/add! "Curve" "V")
        (plot/bind! "Curve" "signal")
        (lab/subscribe! '("signal"))
        (ui/panel-add! "p" "Scenario")
        (ui/button-add! "p" "status" "Status" (lambda () (lab/ping) (scenario/status)))
        (ui/readout-add! "p" "live" "Live voltage" "manual")
        (ui/bind! "p" "live" "signal" 5000)
        (scenario/start-connected! (lambda () (let ((power (lab/get "power")))
                                     (scenario/sleep! 60000) power)))
    "#,
    );
    pump(&mut app, &|app| {
        app.plots
            .series
            .get("Curve")
            .is_some_and(|s| s.points.len() == 1)
            && !app.repl.is_busy()
    });
    assert!(app.repl.scenario_running.load(Ordering::Relaxed));
    assert!(matches!(
        app.repl.scenario_view().0.state,
        super::super::scenario_control::ScenarioState::Running
    ));
    assert!(!app.connection.controls.visible);
    assert_eq!(
        app.connection
            .measurements()
            .get("signal")
            .unwrap()
            .sequence,
        1
    );
    assert!(matches!(app.connection.indicator_measurements(),
        lab_plot::integration::IndicatorMeasurements::Ready(entries)
            if entries["signal"].as_ref().unwrap().sequence == 1));
    respond.send(()).unwrap();
    submit(&mut app.repl, "(lab/ping) (scenario/status)");
    pump(&mut app, &|app| !app.repl.is_busy());
    assert!(app.repl.last_output.contains("waiting"));
    let callback = app.connection.controls.panels[0].controls[0]
        .callback
        .unwrap();
    assert!(app.repl.invoke(callback, CallbackArgs::None));
    pump(&mut app, &|app| !app.repl.is_busy());
    assert!(
        app.connection.controls.panels[0].controls[0]
            .feedback
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("waiting")
    );
    next_sample.send(()).unwrap();
    pump(&mut app, &|app| app.plots.series["Curve"].points.len() == 2);
    assert_eq!(
        app.connection
            .measurements()
            .get("signal")
            .unwrap()
            .sequence,
        2
    );
    assert!(app.connection.stream_error.is_none());
    let (snapshot, _) = app.repl.scenario_view();
    assert!(app.repl.request_scenario_cancel(snapshot.id.unwrap()));
    pump(&mut app, &|app| {
        app.repl.scenario_view().0.state.label() == "Cancelled"
    });
    submit(
        &mut app.repl,
        r#"
        (define caught (box #f))
        (scenario/start-connected! (lambda ()
          (call-with-exception-handler
            (lambda (e) (set-box! caught (to-string e)))
            (lambda () (lab/set! "power" 12)))
          42))
    "#,
    );
    pump(&mut app, &|app| !app.repl.is_busy());
    submit(&mut app.repl, "(scenario/status)");
    pump(&mut app, &|app| !app.repl.is_busy());
    assert!(app.repl.last_output.contains("\"failed\""));
    assert!(
        app.repl.last_output.contains("OutcomeUnknown"),
        "{}",
        app.repl.last_output
    );
    submit(&mut app.repl, "(unbox caught)");
    pump(&mut app, &|app| !app.repl.is_busy());
    assert!(app.repl.last_output.contains("OutcomeUnknown"));
    app.connection.begin_close();
    pump(&mut app, &|app| app.connection.is_closed());
    server.join().unwrap();
}
