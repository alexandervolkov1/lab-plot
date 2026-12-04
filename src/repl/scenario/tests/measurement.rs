use std::{sync::mpsc, thread};

use lab_plot::{
    integration::{IndicatorMeasurements, Integration, Phase},
    plots::PlotState,
    steel_api::register_ui_functions,
    steel_callbacks::SteelCallbacks,
    tcp_client::{ClientOptions, Reading, Request, ScalarValue},
};
use serde_json::{Value, json};

use crate::{
    repl::Repl,
    test_support::{hello, mock, read, send, until_closed},
};

use super::*;

mod connected;

enum Peer {
    Ack(&'static str, Vec<String>),
    Frames(Vec<Value>),
    Eof,
    DropSetReply,
    Finish,
}

struct Wire {
    conn: Integration,
    plots: PlotState,
    tx: mpsc::Sender<Peer>,
    task: thread::JoinHandle<()>,
    sequence: u64,
}

impl Wire {
    fn peer() -> (
        std::net::SocketAddr,
        mpsc::Sender<Peer>,
        thread::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel();
        let (address, task) = mock(move |mut reader| {
            hello(&mut reader);
            while let Ok(action) = rx.recv() {
                match action {
                    Peer::Ack(op, keys) => {
                        let request = read(&mut reader);
                        assert_eq!(request["op"], op);
                        send(
                            &mut reader,
                            json!({"id":request["id"],"status":"ok","keys":keys}),
                        );
                    }
                    Peer::Frames(frames) => {
                        use std::io::Write;
                        let batch: String =
                            frames.into_iter().map(|item| format!("{item}\n")).collect();
                        reader.get_mut().write_all(batch.as_bytes()).unwrap();
                    }
                    Peer::Eof | Peer::DropSetReply => {
                        if matches!(action, Peer::DropSetReply) {
                            assert_eq!(
                                read(&mut reader),
                                json!({"id":3,"op":"set","key":"x","value":10})
                            );
                        }
                        reader
                            .get_mut()
                            .shutdown(std::net::Shutdown::Write)
                            .unwrap();
                        break;
                    }
                    Peer::Finish => break,
                }
            }
            until_closed(&mut reader);
        });
        (address, tx, task)
    }

    fn new(options: ClientOptions) -> Self {
        let (address, tx, task) = Self::peer();
        let mut wire = Self {
            conn: Integration::new(options),
            plots: PlotState::default(),
            tx,
            task,
            sequence: 0,
        };
        wire.conn.sender().connect(address).unwrap();
        wire.pump(|c| c.phase() == Phase::Ready);
        wire
    }

    fn reconnect(mut self) -> Self {
        self.conn.sender().disconnect().unwrap();
        let _ = self.tx.send(Peer::Finish);
        self.pump(|c| c.phase() == Phase::Stopped);
        self.task.join().unwrap();
        let (address, tx, task) = Self::peer();
        self.tx = tx;
        self.task = task;
        self.conn.sender().connect(address).unwrap();
        self.pump(|c| c.phase() == Phase::Ready);
        self
    }

    fn pump(&mut self, done: impl Fn(&Integration) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            self.conn.update(&mut self.plots);
            if done(&self.conn) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "bridge did not make progress: {:?} {:?}",
                self.conn.phase(),
                self.conn.reason
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn subscription(&mut self, enabled: bool) {
        let sender = self.conn.sender();
        let keys = vec!["x".into()];
        let (op, request, ack) = if enabled {
            ("subscribe", Request::Subscribe { keys: keys.clone() }, keys)
        } else {
            ("unsubscribe", Request::Unsubscribe { keys }, vec![])
        };
        let id = sender.request(request).unwrap();
        self.tx.send(Peer::Ack(op, ack)).unwrap();
        let connection = self.conn.connection;
        self.pump(|c| {
            c.journal
                .iter()
                .any(|entry| entry.connection == connection && entry.request_id() == Some(id))
        });
    }

    fn publish(&mut self, frames: Vec<Value>) {
        self.sequence += frames.len() as u64;
        let sequence = self.sequence;
        self.tx.send(Peer::Frames(frames)).unwrap();
        self.pump(|c| {
            c.measurements()
                .get("x")
                .is_some_and(|entry| entry.sequence == sequence)
        });
    }

    fn value(&mut self, value: Value, timestamp: u64) {
        self.publish(vec![sample(value, timestamp)]);
    }

    fn finish(mut self) {
        let _ = self.tx.send(Peer::Finish);
        self.conn.begin_close();
        self.pump(Integration::is_closed);
        self.task.join().unwrap();
    }

    fn fixture(&self) -> Fixture {
        let mut engine = Engine::new();
        let runtime = Runtime::with_measurements(&mut engine, Some(self.conn.sender()));
        Fixture { runtime, engine }
    }
}

fn sample(value: Value, timestamp: u64) -> Value {
    let unit = if value.is_boolean() { "" } else { "degC" };
    json!({"event":"measurement","status":"ok","key":"x","value":value,
           "unit":unit,"completed_at_unix_ms":timestamp})
}

fn read_error() -> Value {
    json!({"event":"measurement","status":"error","key":"x",
           "error":"sensor offline","completed_at_unix_ms":10})
}

fn no_work(f: &Fixture) {
    assert!(matches!(f.runtime.next(Instant::now()), Next::Timer(_)));
}

#[test]
fn latest_waits_skip_intermediate_values_preserve_types_and_remember_sequences() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let mut f = wire.fixture();
    f.eval(
        r#"
        (define checks 0)
        (define (condition x) (set! checks (+ checks 1)) (>= x 10))
        (scenario/start! (lambda ()
          (let ((local 41))
            (let ((n (scenario/wait-until! "x" condition 10000 20000)))
              (scenario/sleep! 0)
              (+ local n)))))
    "#,
    )
    .unwrap();
    f.step();
    assert_eq!(f.field("wait_kind"), "measurement");
    assert_eq!(f.field("wait_key"), "x");
    no_work(&f);
    wire.value(json!(1), 7);
    f.step();
    no_work(&f);
    assert_eq!(f.eval("checks").unwrap(), SteelVal::IntV(1));
    // Both frames arrive while the Engine is occupied. Only the current state counts.
    wire.publish(vec![sample(json!(11), 7), sample(json!(1), 6)]);
    f.step();
    no_work(&f);
    assert_eq!(f.eval("checks").unwrap(), SteelVal::IntV(2));
    wire.value(json!(9007199254740993_i64), 1);
    let check = f.step();
    assert!(!f.runtime.run(&mut f.engine, check, Instant::now()));
    let resume = f.step();
    assert!(!f.runtime.run(&mut f.engine, resume, Instant::now()));
    assert_eq!(f.field("wait_kind"), "timer");
    f.step();
    assert_eq!(f.field("result"), "9007199254741034");
    assert_eq!(f.eval("checks").unwrap(), SteelVal::IntV(3));

    wire.value(json!(1.25), 30);
    f.eval(r#"(scenario/start! (lambda () (scenario/wait-until! "x" float? 10000 0)))"#)
        .unwrap();
    f.step();
    f.step();
    f.step();
    assert_eq!(f.field("result"), "1.25");
    wire.value(json!(true), 30);
    f.eval(
        r#"(scenario/start! (lambda ()
      (list (scenario/wait-until! "x" boolean? 10000 0)
            (scenario/wait-until! "x" boolean? 10000 0))))"#,
    )
    .unwrap();
    for _ in 0..5 {
        f.step();
    }
    assert_eq!(f.field("result"), "(#true #true)");
    wire.finish();
}

#[test]
fn wait_errors_reach_saved_handlers_and_uncaught_errors_stop_the_suffix() {
    let mut wire = Wire::new(ClientOptions::default());
    let mut f = wire.fixture();
    let start = r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 10000 20000)))"#;
    assert!(
        f.eval(r#"(scenario/wait-until! "x" number? 10000 0)"#)
            .unwrap_err()
            .contains("requires a running scenario")
    );
    let subscribe = wire
        .conn
        .sender()
        .request(Request::Subscribe {
            keys: vec!["x".into()],
        })
        .unwrap();
    f.eval(start).unwrap();
    f.step();
    assert!(f.field("error").contains("no confirmed subscription"));
    wire.tx
        .send(Peer::Ack("subscribe", vec!["x".into()]))
        .unwrap();
    wire.pump(|c| {
        c.journal
            .iter()
            .any(|entry| entry.request_id() == Some(subscribe))
    });
    wire.publish(vec![read_error()]);
    f.eval(
        r#"
        (scenario/start! (lambda ()
          (let ((local 41))
            (+ local (call-with-exception-handler
                       (lambda (error-value) 1)
                       (lambda ()
                         (scenario/wait-until! "x" number? 10000 20000)
                         (error "unreachable suffix")))))))
    "#,
    )
    .unwrap();
    for _ in 0..3 {
        f.step();
    }
    assert_eq!(f.field("result"), "42");
    f.eval(start).unwrap();
    for _ in 0..3 {
        f.step();
    }
    assert!(f.field("error").contains("read error: sensor offline"));
    wire.value(json!(9), 10);
    f.eval(start).unwrap();
    for _ in 0..3 {
        f.step();
    }
    assert_eq!(f.field("result"), "9");

    for (source, error) in [
        (
            r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) v) 1000 1000)))"#,
            "must return a Boolean",
        ),
        (
            r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) (error "bad predicate")) 1000 1000)))"#,
            "bad predicate",
        ),
        (
            r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) (scenario/sleep! 1)) 1000 1000)))"#,
            "inside a measurement predicate",
        ),
        (
            r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) (scenario/wait-until! "x" number? 1000 1000)) 1000 1000)))"#,
            "inside a measurement predicate",
        ),
        (
            r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) (scenario/start! (lambda () 1))) 1000 1000)))"#,
            "inside a measurement predicate",
        ),
    ] {
        // Make each datum fresh even under test-runner load.
        wire.value(json!(9), 10);
        f.eval(source).unwrap();
        for _ in 0..3 {
            f.step();
        }
        assert!(f.field("error").contains(error), "{}", f.field("error"));
        assert_eq!(f.eval("(+ 1 2)").unwrap(), SteelVal::IntV(3));
    }
    for source in [
        r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 18446744073709551616 0)))"#,
        r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 0 0)))"#,
        r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 1 -1)))"#,
        r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 1 18446744073709551616)))"#,
    ] {
        f.eval(source).unwrap();
        f.step();
        assert!(f.field("error").contains("integer"));
    }
    wire.finish();
}

#[test]
fn timeout_and_freshness_use_acceptance_time_and_an_absolute_deadline() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let mut f = wire.fixture();
    wire.value(json!(1), u64::MAX);
    let accepted = wire.conn.measurements().get("x").unwrap().received_at;
    f.eval(r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) (> v 1)) 100 20000)))"#).unwrap();
    f.step();
    let Next::Timer(deadline) = f.runtime.next(accepted + Duration::from_millis(101)) else {
        panic!("expired sample must be ignored");
    };
    wire.value(json!(1), 1);
    f.step();
    assert_eq!(f.runtime.next(Instant::now()), Next::Timer(deadline));
    wire.value(json!(2), 0);
    f.step();
    // The true verdict is ready, but the Engine was occupied until the deadline.
    let Next::Ready(resume) = f.runtime.next(deadline) else {
        panic!("ready verdict");
    };
    assert!(f.runtime.run(&mut f.engine, resume, deadline));
    assert!(f.field("error").contains("timeout"));

    f.eval(r#"(scenario/start! (lambda () (scenario/wait-until! "x" (lambda (v) #f) 10000 0)))"#)
        .unwrap();
    for _ in 0..3 {
        f.step();
    }
    assert!(f.field("error").contains("timeout"));
    wire.subscription(false);
    wire.subscription(true);
    f.eval(r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 10000 0)))"#)
        .unwrap();
    f.step();
    wire.value(json!(3), 0);
    f.step();
    f.step();
    assert!(f.field("error").contains("timeout"));
    wire.finish();
}

#[test]
fn subscription_period_survives_retained_acks_and_rejects_readdition() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let mut f = wire.fixture();
    let start = r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 10000 20000)))"#;
    f.eval(start).unwrap();
    f.step();
    wire.subscription(true);
    no_work(&f);
    wire.value(json!(7), 5);
    f.step();
    // A success prepared before unsubscribe may not cross a new period.
    wire.subscription(false);
    wire.subscription(true);
    wire.value(json!(9), 4);
    f.step();
    assert!(f.field("error").contains("subscription period ended"));
    f.eval(start).unwrap();
    for _ in 0..3 {
        f.step();
    }
    assert_eq!(f.field("result"), "9");
    f.eval(start).unwrap();
    f.step();
    wire.subscription(false);
    f.step();
    f.step();
    assert!(f.field("error").contains("subscription period ended"));
    wire.finish();
}

#[test]
fn stop_is_visible_before_gui_drains_terminal_events() {
    for (reason, event) in [
        ("ObservationDataLost", Some("observation_data_lost")),
        ("ObservationStreamClosed", Some("observation_stream_closed")),
        ("Eof", None),
        ("EventQueueOverflow", None),
    ] {
        let mut wire = Wire::new(ClientOptions {
            event_capacity: 4,
            ..Default::default()
        });
        wire.subscription(true);
        let mut f = wire.fixture();
        let _callbacks = SteelCallbacks::new(&mut f.engine);
        register_ui_functions(&mut f.engine, wire.conn.sender());
        f.eval(
            r#"
            (ui/panel-add! "p" "Panel")
            (ui/readout-add! "p" "readout" "Signal" "")
            (ui/bind! "p" "readout" "x" 10000)
        "#,
        )
        .unwrap();
        f.eval(r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 10000 20000)))"#)
            .unwrap();
        f.step();
        wire.value(json!(7), 0);
        assert!(matches!(wire.conn.indicator_measurements(),
            IndicatorMeasurements::Ready(entries) if entries["x"].is_some()));
        f.step();
        match event {
            Some(error) => wire
                .tx
                .send(Peer::Frames(vec![json!({"status":"error","error":error})]))
                .unwrap(),
            None if reason == "Eof" => wire.tx.send(Peer::Eof).unwrap(),
            None => wire
                .tx
                .send(Peer::Frames((0..10).map(|i| sample(json!(i), 0)).collect()))
                .unwrap(),
        }
        let sender = wire.conn.sender();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match sender.measurement_snapshot("x", None) {
                Err(error) if error.contains(reason) => break,
                _ => assert!(Instant::now() < deadline, "{reason}"),
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(wire.conn.phase(), Phase::Ready);
        assert!(matches!(wire.conn.indicator_measurements(),
            IndicatorMeasurements::StreamError(error) if error.contains(reason)));
        f.step();
        assert!(f.field("error").contains(reason), "{}", f.field("error"));
        wire.finish();
    }
}

#[test]
fn live_binding_follows_confirmed_subscription_periods_and_recovers() {
    let mut wire = Wire::new(ClientOptions::default());
    let mut f = wire.fixture();
    let _callbacks = SteelCallbacks::new(&mut f.engine);
    register_ui_functions(&mut f.engine, wire.conn.sender());
    f.eval(include_str!(
        "../../../../tests/fixtures/live-indicators-demo.scm"
    ))
    .unwrap();
    f.eval(r#"(live-indicators-bind-alarm! "x")"#).unwrap();
    wire.pump(|c| c.controls.visible);
    let sample = |conn: &Integration| {
        let IndicatorMeasurements::Ready(mut entries) = conn.indicator_measurements() else {
            panic!("expected a Ready stream");
        };
        assert!(entries.len() <= 1);
        entries.remove("x")
    };
    assert!(sample(&wire.conn).is_none());
    // The peer expects the first wire request to be this explicit subscription.
    wire.subscription(true);
    assert!(matches!(sample(&wire.conn), Some(None)));
    wire.value(json!(false), 9);
    let first = sample(&wire.conn).unwrap().unwrap();
    assert!(matches!(
        first.measurement.reading,
        Reading::Value {
            value: ScalarValue::Boolean(false),
            ..
        }
    ));
    wire.publish(vec![read_error()]);
    assert!(
        matches!(&sample(&wire.conn).unwrap().unwrap().measurement.reading,
        Reading::Error(error) if error == "sensor offline")
    );
    wire.value(json!(true), 7);
    let recovered = sample(&wire.conn).unwrap().unwrap();
    assert_eq!(recovered.connection, first.connection);
    assert!(recovered.sequence > first.sequence);
    assert!(matches!(
        recovered.measurement.reading,
        Reading::Value {
            value: ScalarValue::Boolean(true),
            ..
        }
    ));
    wire.subscription(false);
    assert!(sample(&wire.conn).is_none());
    wire.subscription(true);
    assert!(matches!(sample(&wire.conn), Some(None)));
    wire.value(json!(false), 6);
    wire.conn.sender().disconnect().unwrap();
    assert!(matches!(
        wire.conn.indicator_measurements(),
        IndicatorMeasurements::Disconnected
    ));
    let mut wire = wire.reconnect();
    assert!(sample(&wire.conn).is_none());
    wire.subscription(true);
    assert!(matches!(sample(&wire.conn), Some(None)));
    wire.value(json!(true), 2);
    let current = sample(&wire.conn).unwrap().unwrap();
    assert_ne!(current.connection, first.connection);
    assert!(current.sequence > recovered.sequence);
    assert_eq!(current.measurement.completed_at_unix_ms, 2);
    f.eval(r#"(ui/unbind! "live-demo" "alarm")"#).unwrap();
    wire.pump(|c| sample(c).is_none());
    wire.finish();
}

#[test]
fn check_runs_without_bridge_lock_and_cannot_accept_replaced_or_aged_values() {
    use std::sync::Mutex;

    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let (wake, wakes) = mpsc::sync_channel(1);
    wire.conn.sender().set_measurement_wake(wake);
    let mut f = wire.fixture();
    let (entered, mut observed) = mpsc::channel();
    let (released, release) = mpsc::channel();
    let release = Arc::new(Mutex::new(release));
    f.engine.register_fn("check-gate", move |value: isize| {
        entered.send(value).unwrap();
        release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(8))
            .unwrap();
    });
    f.eval(
        r#"
        (define checks '())
        (define (check! v)
          (set! checks (cons v checks))
          (when (< v 3) (check-gate v))
          #t)
        (scenario/start! (lambda () (scenario/wait-until! "x" check! 1000 20000)))
    "#,
    )
    .unwrap();
    f.step();
    wire.value(json!(1), 100);
    thread::scope(|scope| {
        let observed = &mut observed;
        let wire = &mut wire;
        let released = &released;
        scope.spawn(move || {
            assert_eq!(observed.recv_timeout(Duration::from_secs(8)).unwrap(), 1);
            wire.value(json!(2), 99);
            released.send(()).unwrap();
        });
        f.step();
    });
    // Both publications leave one durable wake, even though no wake was consumed while checking.
    assert_eq!(wakes.try_recv(), Ok(()));
    assert_eq!(wakes.try_recv(), Err(mpsc::TryRecvError::Empty));
    let accepted = wire.conn.measurements().get("x").unwrap().received_at;
    thread::scope(|scope| {
        let observed = &mut observed;
        let released = &released;
        scope.spawn(move || {
            assert_eq!(observed.recv_timeout(Duration::from_secs(8)).unwrap(), 2);
            let expired = accepted + Duration::from_millis(1001);
            thread::sleep(expired.saturating_duration_since(Instant::now()));
            released.send(()).unwrap();
        });
        f.step();
    });
    no_work(&f);
    wire.value(json!(3), 98);
    f.step();
    f.step();
    assert_eq!(f.field("result"), "3");
    assert_eq!(f.eval("checks").unwrap().to_string(), "(3 2 1)");
    wire.finish();
}

#[test]
fn cancellation_timeout_and_failure_release_measurement_predicate_roots() {
    for action in ["cancel", "timeout", "error"] {
        let mut wire = Wire::new(ClientOptions::default());
        wire.subscription(true);
        let mut f = wire.fixture();
        let drops = Arc::new(AtomicUsize::new(0));
        let count = drops.clone();
        f.engine.register_fn("token", move || Token(count.clone()));
        f.eval(
            r#"(scenario/start! (lambda ()
            (let ((cell (box (token))))
              (scenario/wait-until! "x"
                (lambda (v)
                  (if (and (unbox cell) (= v 0)) (error "predicate failed") #f))
                10000 20000))))"#,
        )
        .unwrap();
        f.step();
        collect(&mut f);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        wire.value(json!(if action == "error" { 0 } else { 7 }), 1);
        f.step();
        match action {
            "cancel" => {
                no_work(&f);
                with_registry(|registry| {
                    let id = registry.control.view().0.id.unwrap();
                    assert!(registry.control.request_cancel(id));
                    Ok(())
                })
                .unwrap();
                f.runtime.cancel_requested();
                assert_eq!(f.field("state"), "cancelled");
            }
            "timeout" => {
                no_work(&f);
                f.step();
                f.step();
                assert!(f.field("error").contains("timeout"));
            }
            _ => {
                f.step();
                assert!(f.field("error").contains("predicate failed"));
            }
        }
        collect(&mut f);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        wire.finish();
    }
}

#[test]
fn disconnect_and_reconnect_never_restore_an_old_wait() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let mut f = wire.fixture();
    let start = r#"(scenario/start! (lambda () (scenario/wait-until! "x" number? 10000 20000)))"#;
    f.eval(start).unwrap();
    f.step();
    wire.value(json!(7), 5);
    f.step();
    // Let disconnect, connect and the new acknowledgement all pass before resuming.
    let mut wire = wire.reconnect();
    wire.subscription(true);
    assert!(wire.conn.measurements().get("x").is_none());
    wire.value(json!(8), 4);
    f.step();
    assert!(f.field("error").contains("connection changed"));
    f.eval(start).unwrap();
    for _ in 0..3 {
        f.step();
    }
    assert_eq!(f.field("result"), "8");
    f.eval(start).unwrap();
    f.step();
    wire.conn.sender().disconnect().unwrap();
    f.step();
    f.step();
    assert!(f.field("error").contains("connection is not Ready"));
    wire.finish();
}

#[test]
fn publication_wakes_the_idle_worker_without_an_interactive_request() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let (observed, done) = mpsc::channel();
    let (registered, start) = mpsc::channel();
    let mut repl = Repl::with_measurements(Vec::new(), Some(wire.conn.sender()), move |engine| {
        engine.register_fn("report", move |value: isize| observed.send(value).unwrap());
        engine.register_fn("registering", move || registered.send(()).unwrap());
    });
    assert!(
        repl.submit(
            r#"(scenario/start! (lambda ()
        (registering)
        (report (scenario/wait-until! "x" number? 10000 20000))))"#
                .into(),
            None,
            "start"
        )
    );
    start.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Empty));
    // This may arrive while the thunk is still registering or just after it parks.
    wire.value(json!(15), 0);
    assert_eq!(done.recv_timeout(Duration::from_secs(8)).unwrap(), 15);
    let finish = |repl: &mut Repl| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while repl.is_busy() {
            repl.poll();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    };
    finish(&mut repl);
    assert!(
        repl.submit(
            r#"(scenario/start! (lambda ()
        (call-with-exception-handler
          (lambda (e) (report -1))
          (lambda () (scenario/wait-until! "x" (lambda (v) #f) 10000 20000)))))"#
                .into(),
            None,
            "start"
        )
    );
    finish(&mut repl);
    assert!(repl.submit("(scenario/status)".into(), None, "status"));
    finish(&mut repl);
    assert!(repl.last_output.contains("\"measurement\""));
    repl.begin_close();
    wire.finish();
    assert_eq!(
        done.recv_timeout(Duration::from_secs(8)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}
