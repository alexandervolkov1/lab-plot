use super::super::super::super::scenario_control::{ScenarioState, ScenarioWait};
use super::*;

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn thermal_demo_start_stops_on_session_loss_during_hold() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("virtual.toml");
    // Reach the demo's 22 °C threshold on the first observation.
    let plant = CONFIG.replace(
        "seed = 42",
        "seed = 42\n[virtual_ports.options.initial_state]\nheater_temp = 24.0\nsample_temp = 24.0\nroom_temp = 24.0",
    );
    std::fs::write(&config, plant).unwrap();
    let (first, original) = VirtualServer::start(&config, false);
    let (_second, replacement) = VirtualServer::start(&config, true);

    let mut gui = Gui::new();
    gui.connect(original);
    gui.eval(include_str!(
        "../../../../../tests/fixtures/scenario-thermal-demo.scm"
    ));
    gui.eval(
        r#"
        (define (field fields key) (cadr (assoc key fields)))
        (define (pid-instance snapshot) (car (field snapshot "instances")))
        (define (revision) (field (lab/components) "revision"))
        (lab/subscribe! '("processing/loop/output"))
        "#,
    );
    gui.wait_for_proposal();
    gui.eval(r#"(lab/controller-state! "loop" "auto" (revision))"#);
    gui.invoke("thermal-scenario", "start", CallbackArgs::None);
    gui.until(WAIT, |app| {
        matches!(
            app.repl.scenario_view().0.state,
            ScenarioState::Waiting(ScenarioWait::Timer(_))
        )
    });
    let ScenarioState::Waiting(ScenarioWait::Timer(hold_end)) =
        gui.app.repl.scenario_view().0.state
    else {
        unreachable!();
    };
    assert_eq!(gui.eval(PID_SETPOINT), "35.0");
    let old_id = gui.app.connection.connection;
    drop(first);
    gui.until(WAIT, |app| {
        app.connection.phase() == Phase::Stopped
            && matches!(app.repl.scenario_view().0.state, ScenarioState::Failed(_))
    });
    assert!(gui.app.repl.scenario_view().0.finished_at.unwrap() < hold_end);

    gui.connect(replacement);
    assert_ne!(gui.app.connection.connection, old_id);
    let replacement_revision = gui.eval("(revision)");
    assert!(
        Instant::now() < hold_end,
        "reconnect must precede timer expiration"
    );
    gui.until(WAIT, |_| {
        Instant::now() >= hold_end + Duration::from_millis(200)
    });
    assert!(gui.eval("(scenario/status)").contains("lost its session"));
    assert_eq!(gui.eval(PID_SETPOINT), "20.0");
    assert_eq!(gui.eval("(revision)"), replacement_revision);

    gui.app.connection.begin_close();
    gui.until(WAIT, |app| app.connection.is_closed());
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn arduino_timer_reconnect_same_tcp_server() {
    check_reconnect(false, false);
}

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn arduino_timer_reconnect_to_another_websocket_server() {
    check_reconnect(true, true);
}

fn check_reconnect(ws: bool, different_server: bool) {
    const CONNECTED_START: &str = "(scenario/start-connected! experiment!)";
    assert_eq!(ARDUINO_SCRIPT.matches(CONNECTED_START).count(), 1);
    let independent = ARDUINO_SCRIPT.replace(CONNECTED_START, "(scenario/start! experiment!)");

    for (script, bound) in [(ARDUINO_SCRIPT, true), (independent.as_str(), false)] {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("virtual.toml");
        // Start with a warm virtual plant so a real sample satisfies 30 °C
        // promptly. The 35/30/25 °C program and 30 s hold are unchanged.
        let warm = CONFIG.replace(
            "seed = 42",
            "seed = 42\n[virtual_ports.options.initial_state]\nheater_temp = 32.0\nsample_temp = 32.0\nroom_temp = 32.0",
        );
        let plant = warm.replace(
            "input = \"furnace1/sample_temperature\"",
            "input = \"processing/smooth/value\"",
        ) + r#"
[[processing.components]]
name = "smooth"
type_id = "ema"
max_age_ms = 5000
[processing.components.inputs]
input = "furnace1/sample_temperature"
[processing.components.parameters]
tau = 2.0
"#;
        std::fs::write(&config, plant).unwrap();
        let (_first, endpoint) = VirtualServer::start(&config, ws);
        let second = different_server.then(|| VirtualServer::start(&config, ws));
        let target = second
            .as_ref()
            .map_or_else(|| endpoint.clone(), |(_, addr)| addr.clone());
        let script = write_arduino_script(dir.path(), script, &endpoint);
        let mut gui = Gui::new();
        gui.connect(endpoint);
        gui.app.repl.script.open(&script).unwrap();
        gui.app.repl.run_script();
        gui.until(WAIT, |app| !app.repl.is_busy());
        assert_eq!(gui.app.repl.last_output, "ok");
        gui.eval("(initialize!)");
        gui.wait_for_proposal();
        gui.invoke("controls", "auto", CallbackArgs::Boolean(true));
        gui.eval("(define original-authority (auto-authority))");
        let old_id = gui.app.connection.connection;
        gui.invoke("experiment", "start", CallbackArgs::None);
        gui.until(WAIT, |app| {
            matches!(
                app.repl.scenario_view().0.state,
                ScenarioState::Waiting(ScenarioWait::Timer(_))
            )
        });
        let snapshot = gui.app.repl.scenario_view().0;
        let ScenarioState::Waiting(ScenarioWait::Timer(hold_end)) = snapshot.state else {
            unreachable!();
        };
        assert_eq!(gui.eval(PID_SETPOINT), "35.0");
        let disconnected = Instant::now();
        gui.eval("(lab/disconnect!)");
        gui.until(WAIT, |app| app.connection.phase() == Phase::Stopped);
        if bound {
            gui.until(WAIT, |app| {
                matches!(app.repl.scenario_view().0.state, ScenarioState::Failed(_))
            });
            assert!(gui.app.repl.scenario_view().0.finished_at.unwrap() < hold_end);
            assert!(gui.eval("(scenario/status)").contains("lost its session"));
            eprintln!(
                "connected ws={ws} different_server={different_server}: failed after {:?}",
                disconnected.elapsed()
            );
        }

        gui.connect(target);
        assert_ne!(gui.app.connection.connection, old_id);
        gui.eval("(initialize!)");
        gui.wait_for_proposal();
        if different_server {
            gui.invoke("controls", "auto", CallbackArgs::Boolean(true));
        }
        assert_eq!(
            gui.eval("(equal? original-authority (auto-authority))"),
            "#true"
        );
        let revision = gui.eval(r#"(field (lab/components) "revision")"#);
        if bound {
            gui.until(Duration::from_secs(40), |_| {
                Instant::now() >= hold_end + Duration::from_millis(200)
            });
            let expected = if different_server { "20.0" } else { "35.0" };
            assert_eq!(gui.eval(PID_SETPOINT), expected);
            assert_eq!(gui.eval(r#"(field (lab/components) "revision")"#), revision);
            assert!(gui.eval("(scenario/status)").contains("lost its session"));
            eprintln!(
                "connected ws={ws} different_server={different_server}: kept {expected} °C, revision {revision}"
            );
        } else {
            assert!(
                Instant::now() < hold_end,
                "reconnect must precede timer expiration"
            );
            gui.until(Duration::from_secs(40), |app| {
                !app.repl.scenario_view().0.state.active()
            });
            assert!(matches!(
                gui.app.repl.scenario_view().0.state,
                ScenarioState::Completed(_)
            ));
            assert_eq!(gui.eval(PID_SETPOINT), "25.0");
            eprintln!(
                "independent ws={ws} different_server={different_server}: wrote 25 °C in the new session"
            );
        }
        gui.app.connection.begin_close();
        gui.until(WAIT, |app| app.connection.is_closed());
    }
}

const PID_SETPOINT: &str = r#"
    (field (field (field (pid-instance (lab/components)) "configuration") "parameters") "setpoint")
"#;

struct Gui {
    app: LabPlot,
    ctx: egui::Context,
    frame: eframe::Frame,
}

impl Gui {
    fn new() -> Self {
        Self {
            app: LabPlot::new(Vec::new()),
            ctx: egui::Context::default(),
            frame: eframe::Frame::_new_kittest(),
        }
    }

    fn until(&mut self, timeout: Duration, condition: impl Fn(&LabPlot) -> bool) {
        let deadline = Instant::now() + timeout;
        while !condition(&self.app) {
            let _ = self.ctx.run_logic(&egui::RawInput::default(), |ctx| {
                self.app.logic(ctx, &mut self.frame)
            });
            assert!(
                Instant::now() < deadline,
                "{:?}: {}",
                self.app.repl.scenario_view().0,
                self.app.repl.last_output
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn connect(&mut self, endpoint: String) {
        self.app
            .connection
            .sender()
            .connect_endpoint(endpoint.parse().unwrap())
            .unwrap();
        self.until(WAIT, |app| app.connection.phase() == Phase::Ready);
    }

    fn eval(&mut self, code: &str) -> String {
        submit(&mut self.app.repl, code);
        self.until(WAIT, |app| !app.repl.is_busy());
        let output = &self.app.repl.last_output;
        assert!(!output.starts_with("Error:"), "{output}");
        output.clone()
    }

    fn invoke(&mut self, panel: &str, id: &str, args: CallbackArgs) {
        let find = |app: &LabPlot| {
            let panel = app
                .connection
                .controls
                .panels
                .iter()
                .position(|p| p.id == panel)
                .unwrap();
            let id = app.connection.controls.panels[panel]
                .controls
                .iter()
                .position(|c| c.id == id)
                .unwrap();
            (panel, id)
        };
        let (panel, id) = find(&self.app);
        let control = &self.app.connection.controls.panels[panel].controls[id];
        assert!(control.enabled);
        assert!(self.app.repl.invoke(control.callback.unwrap(), args));
        self.until(WAIT, |app| !app.repl.is_busy());
        self.app.connection.controls.panels[panel].controls[id]
            .feedback
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
    }

    fn wait_for_proposal(&mut self) {
        self.until(WAIT, |app| {
            app.connection
                .measurements()
                .get("processing/loop/output")
                .is_some()
        });
    }
}
