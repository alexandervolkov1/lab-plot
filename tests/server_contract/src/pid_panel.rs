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
    sync::{Mutex, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};
use steel::{SteelVal, steel_vm::engine::Engine};

const VIRTUAL_FURNACE: &str = r#"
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
    for ws in [false, true] {
        let server = start(&ServerConfig::from_toml(VIRTUAL_FURNACE).unwrap()).unwrap();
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
            let check = scope.spawn(|| check_pid_panel(&integration, endpoint));
            while !check.is_finished() {
                integration.lock().unwrap().update(&mut plots);
                thread::sleep(Duration::from_millis(2));
            }
            let result = check.join();
            stop.store(true, std::sync::atomic::Ordering::Release);
            server.join().unwrap();
            result.unwrap();
        });
    }
}
