use lab_plot::{
    control_panels::{CallbackArgs, Control, ControlKind},
    integration::{Integration, Phase},
    plots::PlotState,
    steel_api::{register_lab_functions, register_plot_functions, register_ui_functions},
    steel_callbacks::SteelCallbacks,
    tcp_client::{Endpoint, Reading, ScalarValue},
};
use lab_server::{config::ServerConfig, startup::start};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use steel::{SteelVal, steel_vm::engine::Engine};

const FURNACE_SERVER: &str = r#"
[tcp]
bind = "127.0.0.1:0"
[websocket]
enabled = true
bind = "127.0.0.1:0"
[[virtual_ports]]
id = "simulation"
model = "thermal_plant"
[[devices]]
id = "furnace1"
driver = "virtual"
port = "simulation"
"#;

const INLINE_COMPONENTS: &str = r#"
[[processing.components]]
name = "smooth"
type_id = "ema"
max_age_ms = 5000
[processing.components.inputs]
input = "furnace1/sample_temperature"
[[processing.components]]
name = "loop"
type_id = "pid"
max_age_ms = 5000
[processing.components.inputs]
input = "processing/smooth/value"
[processing.components.parameters]
setpoint = 20.0
output_min = 0.0
output_max = 100.0
[processing.components.binding]
target = "furnace1/power"
command_timeout_ms = 1000
"#;

const EXTERNAL_EXPERIMENT: &str = r#"
schema_version = 1
[[components]]
name = "loop"
type_id = "pid"
max_age_ms = 5000
[components.inputs]
input = "furnace1/sample_temperature"
[components.parameters]
setpoint = 20.0
output_min = 0.0
output_max = 100.0
[components.binding]
target = "furnace1/power"
command_timeout_ms = 1000
"#;

fn wait_for(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the client"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn control(integration: &Mutex<Integration>, name: &str) -> Control {
    let control = integration
        .lock()
        .unwrap()
        .controls
        .panels
        .iter()
        .find(|panel| panel.id == "furnace")
        .and_then(|panel| panel.controls.iter().find(|control| control.id == name))
        .cloned();
    control.unwrap_or_else(|| panic!("missing furnace control {name}"))
}

fn eval(engine: &mut Engine, source: &str) -> Result<Option<SteelVal>, String> {
    engine
        .compile_and_run_raw_program(source.to_owned())
        .map(|mut values| values.pop())
        .map_err(|error| error.to_string())
}

fn check_pid_panel(integration: &Mutex<Integration>, endpoint: Endpoint) {
    let sender = integration.lock().unwrap().sender();
    let mut engine = Engine::new();
    let callbacks = SteelCallbacks::new(&mut engine);
    register_lab_functions(&mut engine, sender.clone());
    register_plot_functions(&mut engine, sender.clone());
    register_ui_functions(&mut engine, sender.clone());
    sender.connect_endpoint(endpoint).unwrap();
    wait_for(|| integration.lock().unwrap().phase() == Phase::Ready);
    let error = eval(&mut engine, "(lab/save!)").unwrap_err();
    assert!(
        error.contains("Server error: no_experiment_file"),
        "{error}"
    );
    eval(
        &mut engine,
        include_str!("../../../scripts/arduino-pid-control.scm"),
    )
    .unwrap();
    // A setpoint observation confirms the PID has computed with a fresh input.
    let wait_setpoint = |expected| {
        wait_for(|| {
            integration
                .lock()
                .unwrap()
                .measurements()
                .get("processing/loop/setpoint")
                .is_some_and(|entry| {
                    entry.measurement.reading
                        == Reading::Value {
                            value: ScalarValue::Float(expected),
                            unit: "degC".into(),
                        }
                })
        });
    };
    wait_setpoint(20.0);
    let invoke = |engine: &mut Engine, id, args| {
        callbacks
            .invoke(engine, control(integration, id).callback.unwrap(), args)
            .map(|_| ())
    };
    invoke(&mut engine, "refresh", CallbackArgs::None).unwrap();
    wait_for(|| control(integration, "power").enabled);
    invoke(&mut engine, "auto", CallbackArgs::Boolean(true)).unwrap();
    eval(
        &mut engine,
        r#"(define before (lab/components))
           (define authority-before (power-output))"#,
    )
    .unwrap();
    for (name, value) in [("setpoint", 35.0), ("kp", 2.5), ("ki", 0.2), ("kd", 0.1)] {
        assert!(
            invoke(&mut engine, "power", CallbackArgs::Number(10.0))
                .unwrap_err()
                .contains("disabled")
        );
        invoke(&mut engine, name, CallbackArgs::Number(value)).unwrap();
        wait_for(|| {
            matches!(control(integration, name).kind, ControlKind::Number { value: actual, .. }
                if actual == value)
        });
    }
    wait_setpoint(35.0);
    assert!(
        eval(&mut engine, r#"(lab/set! power 10)"#)
            .unwrap_err()
            .contains("output_owned")
    );
    for (name, value, error) in [
        ("kp", "-1.0", "invalid_parameter:kp"),
        ("output_max", "90.0", "stop_before_configure"),
    ] {
        let source = format!(r#"(pid-parameter! "{name}" {value})"#);
        assert!(eval(&mut engine, &source).unwrap_err().contains(error));
        wait_for(|| !control(integration, "setpoint").enabled);
        invoke(&mut engine, "refresh", CallbackArgs::None).unwrap();
    }
    let preserved = eval(
        &mut engine,
        r#"(let* ((after (lab/components))
                  (current (pid-instance after))
                  (parameters (field (field current "configuration") "parameters"))
                  (authority (power-output)))
             (and (= (field after "revision") (+ (field before "revision") 4))
                  (equal? (field current "state") "auto")
                  (equal? (field current "binding") (field (pid-instance before) "binding"))
                  (equal? (field authority "owner") (field authority-before "owner"))
                  (equal? (car (field authority "owner")) pid)
                  (= (field authority "generation") (field authority-before "generation"))
                  (= (field parameters "setpoint") 35.0)
                  (= (field parameters "kp") 2.5)
                  (= (field parameters "ki") 0.2)
                  (= (field parameters "kd") 0.1)))"#,
    )
    .unwrap();
    assert!(matches!(preserved, Some(SteelVal::BoolV(true))));
    wait_for(|| !control(integration, "power").enabled);
    invoke(&mut engine, "auto", CallbackArgs::Boolean(false)).unwrap();
    wait_for(|| control(integration, "power").enabled);
}

#[test]
fn pid_panel_retunes_in_auto_without_releasing_a_virtual_output() {
    let config = ServerConfig::from_toml(&format!("{FURNACE_SERVER}{INLINE_COMPONENTS}")).unwrap();
    for ws in [false, true] {
        with_furnace(&config, ws, check_pid_panel);
    }
}

fn with_furnace(
    config: &ServerConfig,
    ws: bool,
    check: impl FnOnce(&Mutex<Integration>, Endpoint) + Send,
) {
    let server = start(config).unwrap();
    let endpoint = if ws {
        format!(
            "ws://{}/application/v1",
            server.websocket_addr().unwrap().unwrap()
        )
        .parse()
        .unwrap()
    } else {
        server.local_addr().unwrap().into()
    };
    let stop = AtomicBool::new(false);
    let integration = Mutex::new(Integration::default());
    let mut plots = PlotState::default();
    thread::scope(|scope| {
        let server = scope.spawn(|| server.run_until(&stop).unwrap());
        let integration = &integration;
        let check = scope.spawn(move || check(integration, endpoint));
        while !check.is_finished() {
            integration.lock().unwrap().update(&mut plots);
            thread::sleep(Duration::from_millis(2));
        }
        let result = check.join();
        stop.store(true, Ordering::Release);
        server.join().unwrap();
        result.unwrap();
    });
}

struct ExperimentFiles(PathBuf);

impl ExperimentFiles {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("lab-plot-save-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let files = Self(dir);
        fs::write(
            files.config(),
            format!("{FURNACE_SERVER}\n[processing]\nfile = \"experiment.toml\"\n"),
        )
        .unwrap();
        fs::write(files.0.join("experiment.toml"), EXTERNAL_EXPERIMENT).unwrap();
        files
    }

    fn config(&self) -> PathBuf {
        self.0.join("server.toml")
    }
}

impl Drop for ExperimentFiles {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.config());
        let _ = fs::remove_file(self.0.join("experiment.toml"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn steel_diagnostics_and_external_experiment_save_over_tcp_and_websocket() {
    for ws in [false, true] {
        let files = ExperimentFiles::new();
        let path = files.config();
        let config = ServerConfig::load(&path).unwrap();
        with_furnace(&config, ws, |integration, endpoint| {
            check_external_save(integration, endpoint, &path);
        });
    }
}

fn check_external_save(integration: &Mutex<Integration>, endpoint: Endpoint, path: &Path) {
    let address = endpoint.clone();
    let sender = integration.lock().unwrap().sender();
    let mut engine = Engine::new();
    register_lab_functions(&mut engine, sender.clone());
    sender.connect_endpoint(endpoint).unwrap();
    wait_for(|| integration.lock().unwrap().phase() == Phase::Ready);
    assert!(matches!(
        eval(&mut engine, "(lab/ping)").unwrap(),
        Some(SteelVal::BoolV(true))
    ));
    eval(
        &mut engine,
        r#"
        (define (field fields key) (cadr (assoc key fields)))
        (define (controller page) (car (field page "instances")))
        (define (power-output)
          (car (filter (lambda (item) (equal? (field item "key") "furnace1/power"))
                       (lab/outputs))))
        (lab/subscribe! '("furnace1/sample_temperature" "processing/loop/setpoint"))
    "#,
    )
    .unwrap();
    let current_sequence = || {
        integration
            .lock()
            .unwrap()
            .measurements()
            .get("processing/loop/setpoint")
            .map(|entry| entry.sequence)
    };
    wait_for(|| current_sequence().is_some());
    let sequence = current_sequence().unwrap();

    eval(
        &mut engine,
        r#"
        (lab/controller-state! "loop" "auto" (field (lab/components) "revision"))
        (define authority (power-output))
        (define changed (lab/parameter-set! "loop" "setpoint" 35.0))
    "#,
    )
    .unwrap();
    let diagnostics = eval(
        &mut engine,
        r#"
        (let* ((d (lab/server-status))
               (s (field d "server"))
               (listeners (field s "listeners"))
               (processing (car (field d "processing"))))
          (and (equal? (field s "state") "running")
               (>= (field s "active_clients") 1)
               (equal? (field (field listeners "tcp") "state") "accepting")
               (equal? (field (field listeners "websocket") "state") "accepting")
               (equal? (field (car (field d "ports")) "id") "simulation")
               (equal? (field (car (field d "devices")) "id") "furnace1")
               (equal? (field processing "name") "loop")
               (equal? (field processing "state") "auto")
               (equal? (field (field d "recorder") "enabled") #false)))
    "#,
    )
    .unwrap();
    assert!(
        matches!(diagnostics, Some(SteelVal::BoolV(true))),
        "{address:?}"
    );
    let saved = eval(
        &mut engine,
        r#"
        (let* ((saved (lab/save!))
               (after (lab/components))
               (output (power-output)))
          (and (= (field saved "revision") (field changed "revision"))
               (= (field after "revision") (field saved "revision"))
               (equal? (field (controller after) "state") "auto")
               (equal? (field (controller after) "binding") (field (controller changed) "binding"))
               (equal? (field output "owner") (field authority "owner"))
               (equal? (car (field output "owner")) "loop")
               (= (field output "generation") (field authority "generation"))))
    "#,
    )
    .unwrap();
    assert!(matches!(saved, Some(SteelVal::BoolV(true))), "{address:?}");
    wait_for(|| current_sequence().is_some_and(|new| new > sequence));
    assert_eq!(integration.lock().unwrap().subscriptions.len(), 2);

    let text = fs::read_to_string(path.with_file_name("experiment.toml")).unwrap();
    assert!(text.contains("schema_version = 1"));
    let reloaded = ServerConfig::load(path)
        .unwrap()
        .processing
        .unwrap()
        .components;
    assert_eq!(reloaded.len(), 1);
    let saved = &reloaded[0];
    assert_eq!(saved.configuration.name, "loop");
    assert_eq!(saved.configuration.parameters["setpoint"], 35.0);
    assert_eq!(saved.binding.as_ref().unwrap().target, "furnace1/power");
}
