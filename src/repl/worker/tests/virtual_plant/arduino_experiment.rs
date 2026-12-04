use lab_plot::control_panels::{Control, ReadoutFormat};

use super::super::super::super::scenario_control::{ScenarioState, ScenarioWait};
use super::*;

mod relay;

const SAMPLE: &str = "furnace1/sample_temperature";
const SETPOINT: &str = "processing/loop/setpoint";
const EMA: &str = r#"
[[processing.components]]
name = "smooth"
type_id = "ema"
max_age_ms = 5000
[processing.components.inputs]
input = "furnace1/sample_temperature"
[processing.components.parameters]
tau = 2.0
"#;

struct AppHarness {
    app: LabPlot,
    ctx: egui::Context,
    frame: eframe::Frame,
    input: egui::RawInput,
}

impl AppHarness {
    fn new(minimized: bool) -> Self {
        Self::with_preloads(minimized, Vec::new())
    }

    fn with_preloads(minimized: bool, preloads: Vec<std::path::PathBuf>) -> Self {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .minimized = Some(minimized);
        Self {
            app: LabPlot::new(preloads),
            ctx: egui::Context::default(),
            frame: eframe::Frame::_new_kittest(),
            input,
        }
    }

    fn until(&mut self, timeout: Duration, condition: impl Fn(&LabPlot) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let _ = self
                .ctx
                .run_logic(&self.input, |ctx| self.app.logic(ctx, &mut self.frame));
            if condition(&self.app) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "connection={:?}, scenario={:?}, REPL={}",
                self.app.connection.reason,
                self.app.repl.scenario_view().0,
                self.app.repl.last_output
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn eval(&mut self, code: &str) -> String {
        submit(&mut self.app.repl, code);
        self.until(WAIT, |app| !app.repl.is_busy());
        let output = &self.app.repl.last_output;
        assert!(
            !output.starts_with("Error:"),
            "{code}: {output}; connection={:?}",
            self.app.connection.reason
        );
        output.clone()
    }

    fn control(&self, panel: &str, id: &str) -> &Control {
        self.app
            .connection
            .controls
            .panels
            .iter()
            .find(|p| p.id == panel)
            .unwrap()
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap()
    }

    fn invoke(&mut self, panel: &str, id: &str, args: CallbackArgs) -> Result<String, String> {
        let control = self.control(panel, id);
        assert!(control.enabled, "{panel}/{id} is disabled");
        let callback = control.callback.unwrap();
        assert!(self.app.repl.invoke(callback, args));
        self.until(WAIT, |app| !app.repl.is_busy());
        self.control(panel, id).feedback.clone().unwrap()
    }

    fn click(&mut self, panel: &str, id: &str) -> String {
        self.invoke(panel, id, CallbackArgs::None).unwrap()
    }

    fn number(&self, id: &str, expected: f64) {
        let kind = &self.control("controls", id).kind;
        assert!(
            matches!(
                kind,
                ControlKind::Number { value, draft, .. } if *value == expected && *draft == expected
            ),
            "{id}: expected {expected}, got {kind:?}"
        );
    }

    fn wait_power(&mut self, percent: f64) {
        self.until(WAIT, |app| {
            app.plots.series["Power"]
                .points
                .back()
                .is_some_and(|point| point.xy[1] == percent)
        });
    }

    fn auto(&mut self, enabled: bool) {
        self.invoke("controls", "auto", CallbackArgs::Boolean(enabled))
            .unwrap();
        assert!(matches!(self.control("controls", "auto").kind,
            ControlKind::Toggle(value) if value == enabled));
        assert!(matches!(self.control("controls", "auto-lamp").kind,
            ControlKind::Indicator { value, .. } if value == enabled));
        assert_eq!(self.control("controls", "power").enabled, !enabled);
    }

    fn load(&mut self, endpoint: &str, program: &str) {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("arduino");
        std::fs::create_dir(&modules).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/arduino");
        for module in ["common.scm", "interface.scm", "model.scm"] {
            std::fs::copy(source.join(module), modules.join(module)).unwrap();
        }
        let default_address = "(define server-address \"127.0.0.1:7240\")";
        let config = std::fs::read_to_string(source.join("config.scm")).unwrap();
        assert_eq!(config.matches(default_address).count(), 1);
        std::fs::write(
            modules.join("config.scm"),
            config.replacen(
                default_address,
                &format!("(define server-address \"{endpoint}\")"),
                1,
            ),
        )
        .unwrap();
        let script = dir.path().join("arduino-experiment.scm");
        std::fs::write(&script, program).unwrap();
        self.app.repl.script.open(&script).unwrap();
        self.app.repl.run_script();
        self.until(WAIT, |app| !app.repl.is_busy());
        assert_eq!(self.app.repl.last_output, "ok");
        assert_eq!(self.app.connection.phase(), Phase::Stopped);
        assert!(self.app.connection.controls.panels.is_empty());
        assert!(!self.app.connection.controls.visible);
        assert_eq!(self.app.plots.panes().len(), 1);
        assert!(self.app.plots.series.is_empty());
        self.eval("(initialize!)");
        self.until(WAIT, |app| {
            app.plots.series.len() == 10
                && app
                    .plots
                    .series
                    .values()
                    .all(|series| !series.points.is_empty())
        });
        assert_eq!(self.app.connection.phase(), Phase::Ready);
        assert_eq!(self.app.connection.subscriptions.len(), 10);
        assert!(self.app.connection.controls.visible);
    }

    fn check_updates(&mut self) {
        let points = self.app.plots.series["Sample"].points.len();
        let first = self
            .app
            .connection
            .measurements()
            .get(SAMPLE)
            .unwrap()
            .sequence;
        self.until(WAIT, |app| {
            app.plots.series["Sample"].points.len() > points
                && matches!(
                    app.connection.indicator_measurements(),
                    lab_plot::integration::IndicatorMeasurements::Ready(entries)
                        if entries.len() == 6
                        && entries.values().all(Option::is_some)
                        && entries[SAMPLE].as_ref().unwrap().sequence > first
                )
        });
        let started = Instant::now();
        assert_eq!(self.eval("(+ 39 3)"), "42");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    fn close(mut self) {
        self.app.connection.begin_close();
        self.until(WAIT, |app| app.connection.is_closed());
    }

    fn reconnect(&mut self, endpoint: &str) {
        self.until(WAIT, |app| app.connection.phase() == Phase::Stopped);
        self.app
            .connection
            .sender()
            .connect_endpoint(endpoint.parse().unwrap())
            .unwrap();
        self.until(WAIT, |app| app.connection.phase() == Phase::Ready);
        self.eval("(initialize!)");
    }

    fn wait_measurement(&mut self) {
        self.until(WAIT, |app| {
            matches!(&app.repl.scenario_view().0.state,
                ScenarioState::Waiting(ScenarioWait::Measurement { key, .. }) if key == SAMPLE)
        });
    }

    fn wait_hold(&mut self) -> Instant {
        self.until(WAIT, |app| {
            matches!(
                app.repl.scenario_view().0.state,
                ScenarioState::Waiting(ScenarioWait::Timer(_))
            )
        });
        match self.app.repl.scenario_view().0.state {
            ScenarioState::Waiting(ScenarioWait::Timer(deadline)) => deadline,
            _ => unreachable!(),
        }
    }

    fn scenario_failure(&mut self) -> Arc<str> {
        self.until(WAIT, |app| !app.repl.scenario_view().0.state.active());
        let snapshot = self.app.repl.scenario_view().0;
        match &snapshot.state {
            ScenarioState::Failed(error) => error.clone(),
            _ => panic!("expected failed scenario: {snapshot:?}"),
        }
    }

    fn scenario_error(&mut self, expected: &str) {
        let error = self.scenario_failure();
        assert!(error.contains(expected), "expected {expected}: {error}");
    }

    fn cancel(&mut self) {
        let id = self.app.repl.scenario_view().0.id.unwrap();
        assert!(self.app.repl.request_scenario_cancel(id));
        self.assert_cancelled();
    }

    fn assert_cancelled(&mut self) {
        self.until(WAIT, |app| !app.repl.scenario_view().0.state.active());
        assert!(matches!(
            self.app.repl.scenario_view().0.state,
            ScenarioState::Cancelled
        ));
    }
}

#[test]
fn arduino_modules_and_experiment_preload_without_side_effects() {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts");
    let mut run = AppHarness::with_preloads(
        false,
        vec![
            scripts.join("arduino/model.scm"),
            scripts.join("arduino-experiment.scm"),
        ],
    );
    run.until(WAIT, |app| !app.repl.is_busy());
    assert_eq!(run.app.repl.history.len(), 2);
    for (entry, file) in run
        .app
        .repl
        .history
        .iter()
        .zip(["model.scm", "arduino-experiment.scm"])
    {
        assert!(entry.ends_with(&format!("{file}\nok")), "{entry}");
    }
    assert_eq!(run.app.connection.phase(), Phase::Stopped);
    assert!(run.app.connection.subscriptions.is_empty());
    assert!(run.app.connection.controls.panels.is_empty());
    assert!(!run.app.connection.controls.visible);
    assert_eq!(run.app.plots.panes().len(), 1);
    assert!(run.app.plots.series.is_empty());
    assert!(!run.app.repl.scenario_view().0.state.active());
    assert_eq!(
        run.eval(
            "(and (procedure? initialize!) (procedure? stage-model!) (procedure? apply-model!))"
        ),
        "#true"
    );
}

fn plant(ws: bool, external: bool) -> (tempfile::TempDir, VirtualServer, String) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("virtual.toml");
    let (main, pid) = CONFIG.split_once("[[processing.components]]").unwrap();
    let pid = pid
        .replace(
            "input = \"furnace1/sample_temperature\"",
            "input = \"processing/smooth/value\"",
        )
        .replace(
            "setpoint = 20.0",
            "setpoint = 20.0\nkp = 2.0\nki = 0.1\nkd = 0.0\nmax_gap = 5.0",
        );
    let components = format!("{EMA}[[processing.components]]{pid}");
    if external {
        let recording = if ws {
            "\n[recording]\nenabled = true\naudit_enabled = true\npath = \"virtual.sqlite3\"\n"
        } else {
            ""
        };
        std::fs::write(
            dir.path().join("experiment.toml"),
            format!(
                "schema_version = 1\n{}",
                components.replace("processing.components", "components")
            ),
        )
        .unwrap();
        std::fs::write(
            &config,
            format!("{main}{recording}\n[processing]\nfile = \"experiment.toml\"\n"),
        )
        .unwrap();
    } else {
        std::fs::write(&config, format!("{main}{components}")).unwrap();
    }
    let (server, endpoint) = VirtualServer::start(&config, ws);
    (dir, server, endpoint)
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE and a real-time thermal run"]
fn complete_arduino_experiment_temperature_program() {
    check_temperature_program(false);
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE and a real-time thermal run"]
fn complete_arduino_experiment_temperature_program_minimized_ws() {
    check_temperature_program(true);
}

fn check_temperature_program(ws: bool) {
    let (_dir, _server, endpoint) = plant(ws, false);
    let mut run = AppHarness::new(ws);
    let transport = if ws { "WS, minimized" } else { "TCP" };
    run.load(&endpoint, ARDUINO_SCRIPT);
    assert!(run.app.plots.series["Sample"].points.back().unwrap().xy[1] < 30.0);
    run.auto(true);
    run.eval("(define initial-authority (power-output))");

    let started = Instant::now();
    eprintln!(
        "{transport}: Start requested at {}",
        chrono::Utc::now().to_rfc3339()
    );
    run.click("experiment", "start");
    run.wait_measurement();
    run.number("setpoint", 35.0);
    eprintln!(
        "{transport}: heating setpoint confirmed at {}",
        chrono::Utc::now().to_rfc3339()
    );
    run.check_updates();
    run.invoke("controls", "kp", CallbackArgs::Number(2.0))
        .unwrap();
    run.until(Duration::from_secs(305), |app| {
        matches!(
            app.repl.scenario_view().0.state,
            ScenarioState::Waiting(ScenarioWait::Timer(_))
        ) || !app.repl.scenario_view().0.state.active()
    });
    let snapshot = run.app.repl.scenario_view().0;
    let ScenarioState::Waiting(ScenarioWait::Timer(deadline)) = snapshot.state else {
        let curve = &run.app.plots.series["Sample"];
        panic!(
            "threshold did not start hold: {snapshot:?}; last sample={:?}",
            curve.points.back().map(|sample| sample.xy[1])
        );
    };
    let hold_started = deadline - Duration::from_secs(30);
    let crossed = chrono::Utc::now();
    eprintln!(
        "{transport}: threshold crossed at {crossed}; {:.3} s after Start",
        hold_started.duration_since(started).as_secs_f64()
    );
    run.check_updates();
    run.invoke("controls", "kd", CallbackArgs::Number(0.0))
        .unwrap();
    assert!(matches!(
        run.app.repl.scenario_view().0.state,
        ScenarioState::Waiting(ScenarioWait::Timer(_))
    ));
    run.until(Duration::from_secs(35), |app| {
        !app.repl.scenario_view().0.state.active()
    });
    let finished = run.app.repl.scenario_view().0;
    let ScenarioState::Completed(result) = &finished.state else {
        panic!("experiment failed: {finished:?}");
    };
    let temperature = result
        .split_once("\"reached-temperature\" ")
        .and_then(|(_, rest)| rest.split_once(')'))
        .and_then(|(number, _)| number.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("missing reached temperature: {result}"));
    let points = &run.app.plots.series["Sample"].points;
    let accepted = points
        .iter()
        .position(|sample| sample.xy[1] == temperature)
        .unwrap();
    assert!(temperature >= 30.0);
    assert!(accepted > 0 && points[accepted - 1].xy[1] < 30.0);
    assert!(result.contains("30000"), "{result}");
    let held = finished.finished_at.unwrap().duration_since(hold_started);
    assert!(held >= Duration::from_secs(30));
    run.number("setpoint", 25.0);
    eprintln!(
        "{transport}: cooling setpoint confirmed at {}; hold through completion {:.3} s; {result}",
        chrono::Utc::now().to_rfc3339(),
        held.as_secs_f64()
    );
    assert_eq!(
        run.eval(r#"(and (equal? (field initial-authority "owner") (field (power-output) "owner"))
                         (= (field initial-authority "generation") (field (power-output) "generation")))"#),
        "#true"
    );
    assert!(run.app.connection.stream_error.is_none());
    run.click("controls", "off");
    run.close();
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn arduino_experiment_registered_controls_over_tcp_and_websocket() {
    for ws in [false, true] {
        let (dir, _server, endpoint) = plant(ws, ws);
        let mut run = AppHarness::new(ws);
        run.load(&endpoint, ARDUINO_SCRIPT);
        assert_eq!(run.app.plots.panes().len(), 4);
        assert_eq!(run.app.connection.controls.panels.len(), 4);
        let keys = [
            (
                "Heater",
                "degC",
                "furnace1/heater_temperature",
                "main",
                [229, 115, 115],
            ),
            ("Sample", "degC", SAMPLE, "main", [100, 181, 246]),
            (
                "Room",
                "degC",
                "furnace1/room_temperature",
                "room",
                [129, 199, 132],
            ),
            ("Power", "%", "furnace1/power", "power", [246, 176, 76]),
            (
                "EMA",
                "degC",
                "processing/smooth/value",
                "main",
                [77, 182, 172],
            ),
            ("Setpoint", "degC", SETPOINT, "main", [189, 189, 189]),
            (
                "PID output",
                "",
                "processing/loop/output",
                "power",
                [179, 157, 219],
            ),
            ("P", "", "processing/loop/p", "pid", [229, 115, 115]),
            ("I", "", "processing/loop/i", "pid", [100, 181, 246]),
            ("D", "", "processing/loop/d", "pid", [129, 199, 132]),
        ];
        for (curve, unit, key, pane, color) in keys {
            let series = &run.app.plots.series[curve];
            assert_eq!(series.unit, unit);
            assert_eq!(series.sample_unit(0), unit);
            assert_eq!(series.key.as_deref(), Some(key));
            assert_eq!(series.pane(), pane);
            assert_eq!(series.color(), Some(color));
        }
        for (id, curve, precision) in [
            ("heater", "Heater", 2),
            ("sample", "Sample", 2),
            ("smooth", "EMA", 2),
            ("room", "Room", 2),
            ("setpoint", "Setpoint", 2),
            ("power", "Power", 1),
        ] {
            let control = run.control("measurements", id);
            assert!(matches!(control.kind, ControlKind::Readout(_)));
            let binding = control.binding.as_ref().unwrap();
            assert_eq!(Some(&binding.key), run.app.plots.series[curve].key.as_ref());
            assert_eq!(binding.max_age, Duration::from_secs(5));
            assert_eq!(control.format, ReadoutFormat::Fixed(precision));
        }
        assert!(matches!(
            run.control("controls", "auto").kind,
            ControlKind::Toggle(false)
        ));
        assert!(matches!(
            run.control("controls", "auto-lamp").kind,
            ControlKind::Indicator { value: false, .. }
        ));
        for (id, value) in [
            ("power", 0.0),
            ("setpoint", 20.0),
            ("kp", 2.0),
            ("ki", 0.1),
            ("kd", 0.0),
        ] {
            run.number(id, value);
        }
        assert_eq!(
            run.eval(r#"(equal? (field (pid-instance (lab/components)) "state") "shadow")"#),
            "#true"
        );
        let first_point = run.app.plots.series["Sample"].points[0].xy;
        let first_callback = run.control("controls", "power").callback;
        run.eval("(initialize!)");
        assert_eq!(run.app.plots.panes().len(), 4);
        assert_eq!(run.app.plots.series.len(), 10);
        assert_eq!(run.app.plots.series["Sample"].points[0].xy, first_point);
        assert_eq!(
            run.app
                .connection
                .controls
                .panels
                .iter()
                .map(|p| p.controls.len())
                .collect::<Vec<_>>(),
            [6, 11, 2, 4]
        );
        assert_eq!(run.control("controls", "power").callback, first_callback);
        assert_eq!(run.app.connection.subscriptions.len(), 10);
        run.invoke("controls", "power", CallbackArgs::Number(12.6))
            .unwrap();
        run.number("power", 13.0);
        run.wait_power(13.0);
        assert_eq!(run.eval("(lab/get power-key)"), "13");
        run.auto(true);
        let callback = run.control("controls", "power").callback.unwrap();
        assert!(run.app.repl.invoke(callback, CallbackArgs::Number(30.0)));
        run.until(WAIT, |app| !app.repl.is_busy());
        assert!(
            run.control("controls", "power")
                .feedback
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("disabled")
        );
        run.eval(
            r#"(define (owner-and-generation)
                       (let ((output (power-output)))
                         (list (field output "owner") (field output "generation"))))
                    (define authority (owner-and-generation))"#,
        );
        for (id, value) in [("setpoint", 21.0), ("kp", 2.5), ("ki", 0.15), ("kd", 0.01)] {
            run.invoke("controls", id, CallbackArgs::Number(value))
                .unwrap();
            run.number(id, value);
            assert_eq!(
                run.eval("(equal? authority (owner-and-generation))"),
                "#true"
            );
        }
        let before = run
            .app
            .connection
            .journal
            .back()
            .unwrap()
            .request_id()
            .unwrap();
        let snapshot = run.click("diagnostics", "refresh");
        let after = run
            .app
            .connection
            .journal
            .back()
            .unwrap()
            .request_id()
            .unwrap();
        assert_eq!(after - before, 2);
        assert_eq!(run.app.connection.subscriptions.len(), 10);
        for field in ["server", "ports", "devices", "processing", "recorder"] {
            assert!(snapshot.contains(&format!("\"{field}\"")), "{snapshot}");
        }
        let recorder = if ws { "running" } else { "disabled" };
        assert!(matches!(&run.control("diagnostics", "status").kind,
            ControlKind::Readout(text) if text == &format!("Server: running; clients: 1; recorder: {recorder}")));
        if ws {
            let before = after;
            let saved = run.click("diagnostics", "save");
            let after = run
                .app
                .connection
                .journal
                .back()
                .unwrap()
                .request_id()
                .unwrap();
            assert_eq!(after - before, 1);
            let file = std::fs::read_to_string(dir.path().join("experiment.toml")).unwrap();
            let revision = run.eval("(field (lab/components) \"revision\")");
            assert_eq!(saved, format!("((\"revision\" {revision}))"));
            for entry in [
                "setpoint = 21.0",
                "kp = 2.5",
                "ki = 0.15",
                "kd = 0.01",
                "furnace1/power",
            ] {
                assert!(file.contains(entry), "{file}");
            }
            assert!(matches!(&run.control("diagnostics", "save-status").kind,
                ControlKind::Readout(text) if text == &format!("Saved revision: {revision}")));
        } else {
            let error = run
                .invoke("diagnostics", "save", CallbackArgs::None)
                .unwrap_err();
            assert!(error.contains("no_experiment_file"), "{error}");
        }
        assert_eq!(
            run.eval("(equal? authority (owner-and-generation))"),
            "#true"
        );
        run.auto(false);
        run.invoke("controls", "power", CallbackArgs::Number(7.7))
            .unwrap();
        run.number("power", 8.0);
        run.click("controls", "off");
        run.number("power", 0.0);
        run.wait_power(0.0);
        assert_eq!(
            run.eval("(list (lab/get power-key) (field (power-output) \"owner\"))"),
            "(0 ())"
        );
        run.check_updates();
        assert!(run.app.connection.stream_error.is_none());
        run.close();
    }
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn arduino_experiment_cancellation_and_authority_between_stages() {
    let (_dir, _server, endpoint) = plant(false, false);
    let mut run = AppHarness::new(false);
    let program = ARDUINO_SCRIPT
        .replace(
            "(define target-temperature 30.0)",
            "(define target-temperature 15.0)",
        )
        .replace(
            "(define holding-time-ms 30000)",
            "(define holding-time-ms 2500)",
        );
    run.load(&endpoint, &program);
    run.auto(true);

    run.click("experiment", "start");
    let hold_end = run.wait_hold();
    let authority = run.eval("(auto-authority)");
    run.invoke("controls", "kd", CallbackArgs::Number(0.01))
        .unwrap();
    run.number("kd", 0.01);
    assert_eq!(run.eval("(auto-authority)"), authority);
    let error = run
        .invoke("experiment", "start", CallbackArgs::None)
        .unwrap_err();
    assert!(error.contains("already active"), "{error}");
    run.cancel();
    run.until(WAIT, |_| Instant::now() > hold_end);
    run.number("setpoint", 35.0);
    assert_eq!(
        run.eval(r#"(equal? (field (pid-instance (lab/components)) "state") "auto")"#),
        "#true"
    );

    run.click("experiment", "start");
    run.wait_hold();
    run.auto(false);
    run.assert_cancelled();
    run.number("setpoint", 35.0);
    run.auto(true);
    run.click("experiment", "start");
    run.wait_hold();
    run.click("controls", "off");
    run.assert_cancelled();
    run.number("power", 0.0);
    run.wait_power(0.0);
    run.number("setpoint", 35.0);
    assert_eq!(
        run.eval("(null? (field (power-output) \"owner\"))"),
        "#true"
    );

    run.auto(true);
    run.click("experiment", "start");
    run.wait_hold();
    run.eval("(pid-state! \"shadow\")");
    run.scenario_error("confirmed Auto authority");
    run.number("setpoint", 35.0);

    run.eval("(pid-state! \"auto\") (refresh!)");
    run.click("experiment", "start");
    run.wait_hold();
    run.eval("(pid-state! \"shadow\") (pid-state! \"auto\")");
    run.scenario_error("authority changed");
    run.number("setpoint", 35.0);
    run.click("controls", "off");
    run.close();
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn arduino_experiment_measurement_wait_cancel_timeout_unsubscribe_and_disconnect() {
    let (_dir, server, endpoint) = plant(true, false);
    let mut run = AppHarness::new(true);
    let program = ARDUINO_SCRIPT
        .replace(
            "(define target-temperature 30.0)",
            "(define target-temperature 1000.0)",
        )
        .replace(
            "(define heating-timeout-ms 300000)",
            "(define heating-timeout-ms 1800)",
        );
    run.load(&endpoint, &program);
    run.auto(true);
    run.click("experiment", "start");
    run.wait_measurement();
    let authority = run.eval("(auto-authority)");
    run.invoke("controls", "kp", CallbackArgs::Number(2.1))
        .unwrap();
    run.number("kp", 2.1);
    assert_eq!(run.eval("(auto-authority)"), authority);
    run.cancel();
    run.click("experiment", "start");
    run.wait_measurement();
    run.scenario_error("timeout");
    run.number("setpoint", 35.0);
    assert_eq!(
        run.eval(r#"(equal? (field (pid-instance (lab/components)) "state") "auto")"#),
        "#true"
    );

    run.click("experiment", "start");
    run.wait_measurement();
    run.eval("(lab/unsubscribe! (list sample-key))");
    run.scenario_error("subscription period ended");
    run.eval("(subscribe!)");
    run.click("experiment", "start");
    run.wait_measurement();
    run.eval("(lab/disconnect!)");
    run.scenario_error("lost its session");
    run.until(WAIT, |app| app.connection.phase() == Phase::Stopped);
    let error = run
        .invoke("diagnostics", "refresh", CallbackArgs::None)
        .unwrap_err();
    assert!(error.contains("not Ready"), "{error}");
    assert!(matches!(&run.control("diagnostics", "status").kind,
        ControlKind::Readout(text) if text == "Refresh required"));
    run.eval("(initialize!)");
    run.number("setpoint", 35.0);
    assert!(matches!(
        run.control("controls", "auto").kind,
        ControlKind::Toggle(true)
    ));
    run.click("experiment", "start");
    run.wait_measurement();
    drop(server);
    run.scenario_error("lost its session");
    run.until(WAIT, |app| app.connection.phase() == Phase::Stopped);
    run.close();
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn arduino_experiment_read_error_and_lost_mutation_replies() {
    let (dir, _server, endpoint) = plant(false, true);
    let wire = relay::Relay::start(&endpoint);
    let mut run = AppHarness::new(false);
    let program = ARDUINO_SCRIPT.replace(
        "(define target-temperature 30.0)",
        "(define target-temperature 1000.0)",
    );
    run.load(&wire.address, &program);
    assert!(!wire.requests().iter().any(|r| matches!(
        r["op"].as_str(),
        Some("set" | "invoke_action")
    ) || r["command"]["action"] == "state"));

    let count = wire.requests().len();
    run.eval("(ui/set-value! \"controls\" \"power\" 40) (ui/set-value! \"controls\" \"auto\" #t)");
    run.number("power", 40.0);
    assert_eq!(wire.requests().len(), count);

    let before = wire.requests().len();
    run.click("diagnostics", "refresh");
    let after = wire.requests();
    let calls: Vec<_> = after[before..]
        .iter()
        .map(|r| r["op"].as_str().unwrap())
        .collect();
    assert_eq!(calls, ["ping", "server_status"]);

    run.click("controls", "refresh");
    run.auto(true);
    run.click("experiment", "start");
    run.wait_measurement();
    wire.fail_sample_read();
    run.scenario_error("injected sample read error");
    run.number("setpoint", 35.0);
    assert_eq!(
        run.eval(r#"(equal? (field (pid-instance (lab/components)) "state") "auto")"#),
        "#true"
    );

    run.invoke("controls", "kp", CallbackArgs::Number(3.0))
        .unwrap();
    wire.drop_reply("save");
    let error = run
        .invoke("diagnostics", "save", CallbackArgs::None)
        .unwrap_err();
    assert!(error.contains("OutcomeUnknown"), "{error}");
    assert!(matches!(&run.control("diagnostics", "save-status").kind,
        ControlKind::Readout(text) if text == "Save not confirmed"));
    wire.assert_acknowledged_once("save");
    let file = std::fs::read_to_string(dir.path().join("experiment.toml")).unwrap();
    assert!(file.contains("kp = 3.0"), "{file}");

    run.reconnect(&endpoint);
    run.invoke("controls", "setpoint", CallbackArgs::Number(26.0))
        .unwrap();
    run.number("setpoint", 26.0);
    run.eval("(lab/disconnect!)");
    let wire = relay::Relay::start(&endpoint);
    run.reconnect(&wire.address);
    assert!(matches!(
        run.control("controls", "auto").kind,
        ControlKind::Toggle(true)
    ));
    wire.drop_reply("parameter_set");
    run.click("experiment", "start");
    let error = run.scenario_failure();
    assert!(error.contains("OutcomeUnknown"), "{error}");
    assert!(error.contains("lost its session"), "{error}");
    wire.assert_acknowledged_once("parameter_set");
    run.reconnect(&endpoint);
    run.number("setpoint", 35.0);
    assert!(matches!(
        run.control("controls", "auto").kind,
        ControlKind::Toggle(true)
    ));
    run.click("controls", "off");
    run.close();
}
