use std::sync::{Arc, Mutex, atomic::Ordering};

use super::*;
use crate::repl::scenario::tests::{Token, collect};
use lab_plot::steel_api::register_lab_functions;

const START: &str = "(scenario/start-connected! (lambda () 42))";

#[test]
fn connected_start_requires_live_ready_at_registration() {
    let mut conn = Integration::default();
    let sender = conn.sender();
    let mut engine = Engine::new();
    let runtime = Runtime::with_measurements(&mut engine, Some(sender.clone()));
    let mut f = Fixture { runtime, engine };
    assert!(f.eval(START).unwrap_err().contains("not Ready"));
    let (endpoint, tx, task) = Wire::peer();
    sender.connect(endpoint).unwrap();
    assert_eq!(conn.phase(), Phase::Connecting);
    assert!(f.eval(START).unwrap_err().contains("not Ready"));
    let mut plots = PlotState::default();
    let deadline = Instant::now() + Duration::from_secs(8);
    while conn.phase() != Phase::Ready {
        conn.update(&mut plots);
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }

    // Close the wire before the GUI observes it. Its cached phase is still Ready.
    tx.send(Peer::Eof).unwrap();
    while sender.connected_session().is_ok() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(conn.phase(), Phase::Ready);
    assert!(f.eval(START).unwrap_err().contains("session stopped"));
    sender.disconnect().unwrap();
    assert_eq!(conn.phase(), Phase::Stopping);
    assert!(f.eval(START).unwrap_err().contains("not Ready"));
    assert_eq!(f.field("state"), "idle");
    f.eval("(scenario/start! (lambda () (scenario/sleep! 0) 7))")
        .unwrap();
    f.step();
    f.step();
    assert_eq!(f.field("result"), "7");
    drop(conn);
    task.join().unwrap();
}

#[test]
fn connected_registration_cannot_start_on_a_replacement_session() {
    let wire = Wire::new(ClientOptions::default());
    let mut f = wire.fixture();
    let id = f.eval(START).unwrap();
    let Next::Ready(selected) = f.runtime.next(Instant::now()) else {
        panic!("scheduled")
    };
    let wire = wire.reconnect();
    assert!(!f.runtime.run(&mut f.engine, selected, Instant::now()));
    assert_eq!(f.field("state"), "failed");
    assert!(f.field("error").contains("client session changed"));
    assert_ne!(f.eval(START).unwrap(), id);
    f.step();
    assert_eq!(f.field("result"), "42");
    wire.finish();
}

#[test]
fn connected_winders_predicates_and_multiple_waits_share_only_the_slice_scope() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let mut f = wire.fixture();
    register_lab_functions(&mut f.engine, wire.conn.sender());
    f.eval(
        r#"
        (define (assert-connected)
          (unless (call-with-exception-handler
                    (lambda (e) (string-contains? (to-string e) "connected scenario"))
                    (lambda () (lab/disconnect!) #f))
            (error "expected connected context")))
        (define (predicate value) (assert-connected) (> value 30))
        (scenario/start-connected! (lambda ()
          (dynamic-wind
            assert-connected
            (lambda ()
              (scenario/sleep! 0)
              (let ((temperature (scenario/wait-until! "x" predicate 5000 20000)))
                (scenario/sleep! 0)
                (+ temperature (scenario/wait-until! "x" predicate 5000 20000))))
            assert-connected)))
        "#,
    )
    .unwrap();
    wire.value(json!(31), 10);
    f.step();
    assert!(
        f.eval(r#"(lab/connect! "127.0.0.1:1")"#)
            .unwrap_err()
            .contains("wait for Stopped")
    );
    for _ in 0..6 {
        f.step();
    }
    assert_eq!(f.field("result"), "62");
    // An ordinary call can still reach the usual bridge phase check.
    assert!(
        f.eval(r#"(lab/connect! "127.0.0.1:1")"#)
            .unwrap_err()
            .contains("wait for Stopped")
    );
    f.eval(
        r#"(scenario/start-connected! (lambda ()
        (scenario/wait-until! "x" (lambda (_) (error "bad predicate")) 10000 20000)))"#,
    )
    .unwrap();
    wire.value(json!(31), 11);
    for _ in 0..3 {
        f.step();
    }
    assert!(f.field("error").contains("bad predicate"));
    assert!(
        f.eval(r#"(lab/connect! "127.0.0.1:1")"#)
            .unwrap_err()
            .contains("wait for Stopped")
    );
    f.eval("(scenario/start-connected! (lambda () (error \"ordinary failure\")))")
        .unwrap();
    f.step();
    assert!(f.field("error").contains("ordinary failure"));
    assert!(
        f.eval(r#"(lab/connect! "127.0.0.1:1")"#)
            .unwrap_err()
            .contains("wait for Stopped")
    );
    wire.finish();
}

#[test]
fn disconnect_wakes_long_waits_and_releases_connected_roots() {
    for measurement in [false, true] {
        let mut wire = Wire::new(ClientOptions::default());
        wire.subscription(true);
        let (wake, notified) = mpsc::sync_channel(1);
        wire.conn.sender().set_measurement_wake(wake);
        let mut f = wire.fixture();
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = drops.clone();
        f.engine
            .register_fn("token", move || Token(observed.clone()));
        f.eval(if measurement {
            r#"(scenario/start-connected! (lambda ()
                 (let ((cell (box (token))))
                   (scenario/wait-until! "x" (lambda (_) (not (unbox cell))) 5000 3600000)
                   (unbox cell))))"#
        } else {
            r#"(scenario/start-connected! (lambda ()
                 (let ((cell (box (token))))
                   (scenario/sleep! 3600000)
                   (unbox cell))))"#
        })
        .unwrap();
        f.step();
        collect(&mut f);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert!(matches!(f.runtime.next(Instant::now()), Next::Timer(_)));
        if measurement {
            wire.tx.send(Peer::Eof).unwrap();
            wire.pump(|conn| conn.phase() == Phase::Stopped);
        } else {
            wire.conn.sender().disconnect().unwrap();
        }
        notified.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(f.runtime.next(Instant::now()), Next::Idle);
        assert!(f.field("error").contains("lost its session"));
        collect(&mut f);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        wire.finish();
    }
}

#[test]
fn connected_cancel_sends_nothing_and_a_later_loss_cannot_replace_it() {
    let wire = Wire::new(ClientOptions::default());
    let mut f = wire.fixture();
    register_lab_functions(&mut f.engine, wire.conn.sender());
    f.eval(
        r#"(scenario/start-connected! (lambda ()
                 (scenario/sleep! 3600000) (lab/set! "x" 10)))"#,
    )
    .unwrap();
    f.step();
    assert_eq!(f.eval("(scenario/cancel!)").unwrap(), SteelVal::BoolV(true));
    assert_eq!(f.eval("(lab/disconnect!)").unwrap(), SteelVal::BoolV(true));
    assert_eq!(f.runtime.next(Instant::now()), Next::Idle);
    assert_eq!(f.field("state"), "cancelled");
    wire.finish();
}

#[test]
fn connected_cancelled_predicate_cannot_leak_uncertainty_to_the_next_scenario() {
    let mut wire = Wire::new(ClientOptions::default());
    wire.subscription(true);
    let mut f = wire.fixture();
    register_lab_functions(&mut f.engine, wire.conn.sender());
    let observed = Arc::new(Mutex::new(None));
    let recorded = observed.clone();
    f.engine.register_fn("record-error", move |error: String| {
        *recorded.lock().unwrap() = Some(error);
    });
    f.eval(
        r#"(scenario/start-connected! (lambda ()
          (scenario/wait-until! "x"
            (lambda (_)
              (unless (scenario/cancel!) (error "cancel rejected"))
              (call-with-exception-handler
                (lambda (error) (record-error (to-string error)) #f)
                (lambda () (lab/set! "x" 10))))
            5000 20000)))"#,
    )
    .unwrap();
    f.step();
    wire.value(json!(31), 10);
    let task = thread::spawn(move || {
        wire.tx.send(Peer::DropSetReply).unwrap();
        wire.pump(|conn| conn.phase() == Phase::Stopped);
        wire.reconnect()
    });
    f.step();
    let wire = task.join().unwrap();
    assert_eq!(f.field("state"), "cancelled");
    assert!(
        observed
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|error| error.contains("OutcomeUnknown"))
    );
    let cancelled_uncertainty = with_registry(|registry| Ok(registry.uncertain.clone())).unwrap();

    f.eval("(scenario/start-connected! (lambda () (scenario/sleep! 3600000)))")
        .unwrap();
    f.step();
    wire.conn.sender().disconnect().unwrap();
    assert_eq!(f.runtime.next(Instant::now()), Next::Idle);
    assert_eq!(f.field("state"), "failed");
    let error = f.field("error");
    assert!(error.contains("lost its session"), "{error}");
    assert!(!error.contains("OutcomeUnknown"), "{error}");
    assert_eq!(cancelled_uncertainty, None);
    wire.finish();
}

#[test]
fn replaced_session_rejects_both_request_paths_after_slice_entry_even_if_caught() {
    let wire = Wire::new(ClientOptions::default());
    let mut f = wire.fixture();
    let sender = wire.conn.sender();
    register_lab_functions(&mut f.engine, sender.clone());
    f.engine.register_fn("direct-ping", move || {
        sender.request(Request::Ping).map(|_| true)
    });
    let errors = Arc::new(Mutex::new(Vec::new()));
    let recorded = errors.clone();
    f.engine.register_fn("record-error", move |error: String| {
        recorded.lock().unwrap().push(error);
    });
    let (entered, entry) = mpsc::sync_channel(0);
    let (replaced, ready) = mpsc::sync_channel(0);
    let ready = Mutex::new(ready);
    f.engine.register_fn("switch-session", move || {
        entered.send(()).unwrap();
        ready
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        true
    });
    let task = thread::spawn(move || {
        entry.recv_timeout(Duration::from_secs(20)).unwrap();
        let wire = wire.reconnect();
        replaced.send(()).unwrap();
        wire
    });
    f.eval(
        r#"
        (define (remember thunk)
          (call-with-exception-handler
            (lambda (e) (record-error (to-string e)) #f)
            thunk))
        (scenario/start-connected! (lambda ()
          (switch-session)
          (remember (lambda () (direct-ping)))
          (remember (lambda () (lab/ping)))
          (remember (lambda () (lab/describe)))
          (remember (lambda () (lab/get "x")))
          (remember (lambda () (lab/subscribe! '("x"))))
          (remember (lambda () (lab/unsubscribe! '("x"))))
          (remember (lambda () (lab/set! "x" 42)))
          (remember (lambda () (lab/invoke-action! "x")))
          (remember (lambda () (lab/components)))
          (remember (lambda () (lab/save!)))
          99))
        "#,
    )
    .unwrap();
    f.step();
    let wire = task.join().unwrap();
    assert_eq!(f.field("state"), "failed");
    let failure = f.field("error");
    assert!(failure.contains("client session changed"), "{failure}");
    let errors = errors.lock().unwrap();
    assert_eq!(errors.len(), 10, "{failure}: {errors:?}");
    assert!(
        errors
            .iter()
            .all(|e| e.contains("NotSent") && e.contains("client session changed"))
    );
    assert!(
        f.eval(r#"(lab/connect! "127.0.0.1:1")"#)
            .unwrap_err()
            .contains("wait for Stopped")
    );
    f.eval(START).unwrap();
    f.step();
    assert_eq!(f.field("result"), "42");
    wire.finish();
}
