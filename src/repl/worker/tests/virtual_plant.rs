use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use eframe::{App, egui};
use lab_plot::{integration::Phase, tcp_client::Endpoint};

use super::*;
use crate::LabPlot;

mod arduino_experiment;
mod connected;

const ARDUINO_SCRIPT: &str = include_str!("../../../../scripts/arduino-experiment.scm");

fn write_arduino_script(dir: &Path, program: &str, endpoint: &str) -> PathBuf {
    let modules = dir.join("arduino");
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
    let script = dir.join("arduino-experiment.scm");
    std::fs::write(&script, program).unwrap();
    script
}

struct VirtualServer {
    child: Child,
    logging: Option<thread::JoinHandle<()>>,
}

impl VirtualServer {
    fn start(config: &Path, ws: bool) -> (Self, String) {
        let exe = std::env::var_os("LAB_PLOT_VIRTUAL_SERVER_EXE")
            .expect("set LAB_PLOT_VIRTUAL_SERVER_EXE to the lab-server executable");
        let mut server = Self {
            child: Command::new(exe)
                .arg("--config")
                .arg(config)
                .current_dir(config.parent().unwrap())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
            logging: None,
        };
        let stdout = server.child.stdout.take().unwrap();
        let (output, lines) = mpsc::channel();
        server.logging = Some(thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = output.send(line);
            }
        }));
        let prefix = if ws {
            "WebSocket server listening on "
        } else {
            "TCP server listening on "
        };
        loop {
            let line = lines.recv_timeout(WAIT).unwrap();
            if let Some(address) = line.strip_prefix(prefix) {
                return (server, address.to_owned());
            }
        }
    }
}

impl Drop for VirtualServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(logging) = self.logging.take() {
            let _ = logging.join();
        }
    }
}

const CONFIG: &str = r#"
[tcp]
bind = "127.0.0.1:0"
[websocket]
enabled = true
bind = "127.0.0.1:0"
[[virtual_ports]]
id = "furnace"
model = "thermal_plant"
[virtual_ports.options]
seed = 42
[[devices]]
id = "furnace1"
driver = "virtual"
port = "furnace"
[[processing.components]]
name = "loop"
type_id = "pid"
max_age_ms = 5000
[processing.components.inputs]
input = "furnace1/sample_temperature"
[processing.components.parameters]
setpoint = 20.0
output_min = 0.0
output_max = 100.0
[processing.components.binding]
target = "furnace1/power"
command_timeout_ms = 1000
"#;

#[test]
#[ignore = "requires LAB_PLOT_VIRTUAL_SERVER_EXE pointing to lab-server v0.2.0"]
fn thermal_measurement_wait_retunes_auto_over_tcp_and_websocket() {
    for ws in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("virtual.toml");
        std::fs::write(&config, CONFIG).unwrap();
        let (_server, endpoint) = VirtualServer::start(&config, ws);
        check_plant(endpoint.parse().unwrap());
    }
}

fn check_plant(endpoint: Endpoint) {
    const KEY: &str = "furnace1/sample_temperature";
    let mut app = LabPlot::new(Vec::new());
    let ctx = egui::Context::default();
    let mut frame = eframe::Frame::_new_kittest();
    let mut input = egui::RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .minimized = Some(true);
    let mut pump = |app: &mut LabPlot, done: &dyn Fn(&LabPlot) -> bool| {
        let deadline = Instant::now() + WAIT;
        while !done(app) {
            let _ = ctx.run_logic(&input, |ctx| app.logic(ctx, &mut frame));
            assert!(
                Instant::now() < deadline,
                "virtual plant timeout: {:?}",
                app.connection.reason
            );
            thread::sleep(Duration::from_millis(2));
        }
    };
    app.connection.sender().connect_endpoint(endpoint).unwrap();
    pump(&mut app, &|app| app.connection.phase() == Phase::Ready);
    let mut eval = |app: &mut LabPlot, source: &str| {
        submit(&mut app.repl, source);
        pump(app, &|app| !app.repl.is_busy());
        assert!(
            !app.repl.last_output.starts_with("Error:"),
            "{}",
            app.repl.last_output
        );
        app.repl.last_output.clone()
    };
    eval(
        &mut app,
        include_str!("../../../../tests/fixtures/scenario-thermal-demo.scm"),
    );
    eval(
        &mut app,
        r#"
        (define (field fields key) (cadr (assoc key fields)))
        (lab/subscribe! '("furnace1/sample_temperature" "furnace1/power" "processing/loop/setpoint"))
    "#,
    );
    eval(
        &mut app,
        r#"
        (define permit (box #f))
        (define (check-temperature temperature) (and (unbox permit) (>= temperature 15.0)))
        (define (run-experiment!)
          (lab/parameter-set! "loop" "setpoint" 35.0)
          (let ((temperature (scenario/wait-until! "furnace1/sample_temperature"
                                                   check-temperature 5000 20000)))
            (scenario/sleep! 15)
            (lab/parameter-set! "loop" "setpoint" 25.0)
            (list "temperature reached" temperature)))
    "#,
    );
    let deadline = Instant::now() + WAIT;
    while app
        .connection
        .measurements()
        .get("processing/loop/setpoint")
        .is_none()
    {
        assert!(Instant::now() < deadline, "no fresh PID proposal");
        eval(&mut app, "(lab/status)");
    }
    eval(
        &mut app,
        r#"
        (lab/controller-state! "loop" "auto" (field (lab/components) "revision"))
        (define (authority)
          (let ((out (car (lab/outputs))))
            (list (field out "owner") (field out "generation"))))
        (define before (authority))
        (scenario/start! run-experiment!)
    "#,
    );
    assert!(eval(&mut app, "(scenario/status)").contains("\"measurement\""));
    let first = app.connection.measurements().get(KEY).unwrap().sequence;
    use super::super::super::scenario_control::{ScenarioState, ScenarioWait};
    assert!(matches!(
        &app.repl.scenario_view().0.state,
        ScenarioState::Waiting(ScenarioWait::Measurement { key, deadline })
            if key == KEY && *deadline > Instant::now()
    ));
    pump(&mut app, &|app| {
        app.connection
            .measurements()
            .get(KEY)
            .is_some_and(|entry| entry.sequence > first)
    });
    pump(&mut app, &|app| {
        matches!(
            app.connection.indicator_measurements(),
            lab_plot::integration::IndicatorMeasurements::Ready(entries)
                if entries[KEY].as_ref().is_some_and(|entry| entry.sequence > first)
                    && entries["furnace1/power"].is_some()
                    && !entries.contains_key("processing/loop/setpoint")
        )
    });
    assert!(app.plots.series["Virtual sample"].points.len() >= 2);
    submit(&mut app.repl, "(set-box! permit #t) (+ 39 3)");
    pump(&mut app, &|app| !app.repl.is_busy());
    assert!(app.repl.last_output.ends_with("42"));

    let deadline = Instant::now() + WAIT;
    loop {
        submit(&mut app.repl, "(scenario/status)");
        pump(&mut app, &|app| !app.repl.is_busy());
        if app.repl.last_output.contains("\"completed\"") {
            assert!(app.repl.last_output.contains("temperature reached"));
            break;
        }
        assert!(
            !app.repl.last_output.contains("\"failed\""),
            "{}",
            app.repl.last_output
        );
        assert!(Instant::now() < deadline, "{}", app.repl.last_output);
        thread::sleep(Duration::from_millis(25));
    }
    submit(
        &mut app.repl,
        r#"
        (let ((controller (car (field (lab/components) "instances"))))
          (and (equal? (field controller "state") "auto")
               (equal? before (authority))
               (equal? (car (car before)) "loop")
               (= (field (field (field controller "configuration") "parameters") "setpoint") 25.0)))
    "#,
    );
    pump(&mut app, &|app| !app.repl.is_busy());
    assert_eq!(app.repl.last_output, "#true");
    assert_eq!(app.connection.phase(), Phase::Ready);
    assert!(app.connection.stream_error.is_none());
    app.connection.begin_close();
    pump(&mut app, &|app| app.connection.is_closed());
}
