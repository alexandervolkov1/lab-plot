use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use steel::rvals::Custom;

use super::*;

mod measurement;

struct Fixture {
    runtime: Runtime,
    engine: Engine,
}

impl Fixture {
    fn new() -> Self {
        let mut engine = Engine::new();
        let runtime = Runtime::new(&mut engine);
        Self { runtime, engine }
    }

    fn eval(&mut self, source: &'static str) -> Result<SteelVal, String> {
        let result = self
            .engine
            .run(source)
            .map(|mut values| values.pop().unwrap());
        self.runtime.evaluation_finished(result.is_ok());
        result.map_err(|error| error.to_string())
    }

    fn step(&mut self) -> Ready {
        let now = match self.runtime.next(Instant::now()) {
            Next::Timer(deadline) => deadline,
            _ => Instant::now(),
        };
        let Next::Ready(ready) = self.runtime.next(now) else {
            panic!("no runnable scenario");
        };
        assert!(self.runtime.run(&mut self.engine, ready, now));
        ready
    }

    fn field(&mut self, key: &str) -> String {
        let value = self.eval("(scenario/status)").unwrap();
        let SteelVal::ListV(fields) = value else {
            panic!("{value}");
        };
        for field in fields.iter() {
            if let SteelVal::ListV(pair) = field
                && matches!(&pair[0], SteelVal::StringV(s) if s.as_str() == key)
            {
                return match &pair[1] {
                    SteelVal::StringV(s) => s.as_str().to_owned(),
                    value => value.to_string(),
                };
            }
        }
        panic!("missing scenario status field {key}");
    }
}

#[test]
fn nested_calls_preserve_locals_pending_arithmetic_and_live_globals() {
    let mut f = Fixture::new();
    assert_eq!(f.field("state"), "idle");
    f.eval(
        r#"
        (define factor 1)
        (define effects '())
        (define (set-factor! x) (set! factor x))
        (define (note! x) (set! effects (cons x effects)))
        (define (walk n x)
          (if (= n 0)
              (+ x (begin (scenario/sleep! 100000) factor))
              (+ n (walk (- n 1) x))))
        (define (experiment!)
          (define x 10)
          (note! x)
          (scenario/sleep! 100000)
          (set! x (+ x 5))
          (note! x)
          (walk 4 x))
        (scenario/start! experiment!)
    "#,
    )
    .unwrap();
    assert_eq!(f.field("state"), "scheduled");
    f.step();
    assert_eq!(f.field("state"), "waiting");
    assert_eq!(f.field("wait_kind"), "timer");
    let Next::Timer(deadline) = f.runtime.next(Instant::now()) else {
        panic!("expected timer");
    };
    assert_eq!(
        f.runtime.next(deadline - Duration::from_nanos(1)),
        Next::Timer(deadline)
    );
    f.eval("(set-factor! 7)").unwrap();
    assert_eq!(f.eval("(+ 2 3)").unwrap(), SteelVal::IntV(5));
    let first = f.step();
    let second = f.step();
    assert_ne!(first, second);
    assert_eq!(f.field("result"), "32");
    assert_eq!(f.field("state"), "completed");
    assert_eq!(f.eval("effects").unwrap().to_string(), "(15 10)");
    assert!(!f.runtime.run(&mut f.engine, first, Instant::now()));
    assert!(!f.runtime.run(&mut f.engine, second, Instant::now()));
}

#[test]
fn lifecycle_cancellation_and_failed_parent_evaluation() {
    let mut f = Fixture::new();
    assert_eq!(
        f.eval("(scenario/cancel!)").unwrap(),
        SteelVal::BoolV(false)
    );
    f.eval(
        r#"
        (define effects 0)
        (define (note!) (set! effects (+ effects 1)))
        (define (experiment!) (note!) (scenario/sleep! 0) (note!) effects)
    "#,
    )
    .unwrap();
    assert_eq!(
        f.eval("(begin (scenario/start! experiment!) (scenario/cancel!))")
            .unwrap(),
        SteelVal::BoolV(true)
    );
    assert_eq!(f.field("state"), "cancelled");
    assert_eq!(f.eval("effects").unwrap(), SteelVal::IntV(0));
    assert_eq!(
        f.eval("(scenario/cancel!)").unwrap(),
        SteelVal::BoolV(false)
    );
    assert!(
        f.eval(r#"(begin (note!) (scenario/start! experiment!) (error "parent"))"#)
            .unwrap_err()
            .contains("parent")
    );
    assert_eq!(f.field("state"), "cancelled");
    assert_eq!(f.eval("effects").unwrap(), SteelVal::IntV(1));
    let id = f.eval("(scenario/start! experiment!)").unwrap();
    assert_eq!(id, SteelVal::IntV(3));
    assert!(
        f.eval("(scenario/start! experiment!)")
            .unwrap_err()
            .contains("already active")
    );
    f.step();
    let Next::Ready(stale) = f.runtime.next(Instant::now()) else {
        panic!("zero wait must be ready");
    };
    assert_eq!(f.eval("(scenario/cancel!)").unwrap(), SteelVal::BoolV(true));
    assert_eq!(
        f.eval("(scenario/cancel!)").unwrap(),
        SteelVal::BoolV(false)
    );
    f.eval("(scenario/start! experiment!)").unwrap();
    f.step();
    assert!(!f.runtime.run(&mut f.engine, stale, Instant::now()));
    f.step();
    assert_eq!(f.field("result"), "4");
    assert_eq!(f.field("id"), "4");
}

#[test]
fn invalid_arguments_fail_with_usable_engine_and_zero_wait_returns_void() {
    let mut f = Fixture::new();
    for (source, error) in [
        ("(scenario/sleep! 1)", "requires a running scenario"),
        (
            "(scenario/start! 1)",
            "procedure callable with zero arguments",
        ),
        (
            "(scenario/start! (lambda (x) x))",
            "procedure callable with zero arguments",
        ),
        (
            "(scenario/start! (lambda (x . rest) x))",
            "procedure callable with zero arguments",
        ),
        (
            "(scenario/start! car)",
            "procedure callable with zero arguments",
        ),
    ] {
        assert!(f.eval(source).unwrap_err().contains(error), "{source}");
        assert_eq!(f.field("state"), "idle");
    }
    for source in [
        "(scenario/start! (lambda () (scenario/sleep! -1)))",
        "(scenario/start! (lambda () (scenario/sleep! 1.0)))",
        "(scenario/start! (lambda () (scenario/sleep! #t)))",
        "(scenario/start! (lambda () (scenario/sleep! 18446744073709551616)))",
    ] {
        f.eval(source).unwrap();
        f.step();
        assert_eq!(f.field("state"), "failed");
        assert!(f.field("error").contains("nonnegative integer"));
    }
    f.eval("(scenario/start! (lambda args (void? (scenario/sleep! 0))))")
        .unwrap();
    f.step();
    assert_eq!(f.field("state"), "waiting");
    f.step();
    assert_eq!(f.field("result"), "#true");
    f.eval("(scenario/start! (lambda () 15))").unwrap();
    f.step();
    assert_eq!(f.field("result"), "15");
}

#[test]
fn failures_before_and_after_yield_release_dispatcher_and_preserve_unrelated_runs() {
    let mut f = Fixture::new();
    f.eval(r#"(scenario/start! (lambda () (error "before")))"#)
        .unwrap();
    f.step();
    assert!(f.field("error").contains("before"));
    f.eval(
        r#"
        (scenario/start! (lambda ()
          (scenario/sleep! 0)
          (error "after")))
    "#,
    )
    .unwrap();
    f.step();
    assert!(
        f.eval(r#"(error "unrelated")"#)
            .unwrap_err()
            .contains("unrelated")
    );
    assert_eq!(f.field("state"), "waiting");
    f.step();
    assert_eq!(f.field("state"), "failed");
    assert!(f.field("error").contains("after"));
    f.eval("(scenario/start! (lambda () 42))").unwrap();
    f.step();
    assert_eq!(f.field("result"), "42");
}

#[test]
fn cooperative_wind_and_nested_handlers_span_slices() {
    let mut f = Fixture::new();
    f.eval(
        r#"
        (define trace '())
        (define (note x) (set! trace (cons x trace)))
        (scenario/start! (lambda ()
          (call-with-exception-handler
            (lambda (e) (note 'outer) 42)
            (lambda ()
              (dynamic-wind
                (lambda () (note 'enter))
                (lambda ()
                  (call-with-exception-handler
                    (lambda (e) (note 'inner) (raise-error e))
                    (lambda () (scenario/sleep! 0) (error "after wait"))))
                (lambda () (note 'exit)))))))
    "#,
    )
    .unwrap();
    f.step();
    assert_eq!(f.eval("trace").unwrap().to_string(), "(exit enter)");
    assert!(
        f.eval(r#"(error "unrelated")"#)
            .unwrap_err()
            .contains("unrelated")
    );
    f.step();
    assert_eq!(f.field("result"), "42");
    assert_eq!(
        f.eval("trace").unwrap().to_string(),
        "(outer exit inner enter exit enter)"
    );
    f.eval(r#"(scenario/start! (lambda () (+ 2 (call/cc (lambda (return) (return 40) 0)))))"#)
        .unwrap();
    f.step();
    assert_eq!(f.field("result"), "42");
}

#[test]
fn standard_user_continuation_cannot_enter_a_parked_or_cancelled_scenario() {
    let mut f = Fixture::new();
    f.eval(
        r#"
        (define saved #f)
        (define effects 0)
        (scenario/start! (lambda ()
          (call/cc (lambda (k) (set! saved k)))
          (set! effects (+ effects 1))
          (scenario/sleep! 100000)
          effects))
    "#,
    )
    .unwrap();
    f.step();
    assert!(
        f.eval("(saved #f)")
            .unwrap_err()
            .contains("outside its dispatch")
    );
    assert_eq!(f.field("state"), "waiting");
    assert_eq!(f.eval("effects").unwrap(), SteelVal::IntV(1));
    f.eval("(scenario/cancel!)").unwrap();
    assert!(
        f.eval("(saved #f)")
            .unwrap_err()
            .contains("outside its dispatch")
    );
    assert_eq!(f.field("state"), "cancelled");
    assert_eq!(f.eval("effects").unwrap(), SteelVal::IntV(1));
    f.eval("(set! saved #f)").unwrap();
    f.eval("(scenario/start! (lambda () 7))").unwrap();
    f.step();
    assert_eq!(f.field("result"), "7");
}

struct Token(Arc<AtomicUsize>);

impl Custom for Token {}

impl Drop for Token {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn collect(f: &mut Fixture) {
    f.eval(
        r#"
        (#%gc-collect)
        (let loop ((n 300000))
          (if (= n 0) #t (begin (box n) (loop (- n 1)))))
        (#%gc-collect)
    "#,
    )
    .unwrap();
}

fn install_token_scenario(f: &mut Fixture) -> Arc<AtomicUsize> {
    let drops = Arc::new(AtomicUsize::new(0));
    let observed = drops.clone();
    f.engine
        .register_fn("token", move || Token(observed.clone()));
    f.eval(
        r#"
        (define (experiment)
          (let ((cell (box (token))))
            (scenario/sleep! 0)
            (if (unbox cell) 42 0)))
        (scenario/start! experiment)
    "#,
    )
    .unwrap();
    drops
}

#[test]
fn parked_stack_survives_gc_and_releases_captured_objects() {
    let mut f = Fixture::new();
    let drops = install_token_scenario(&mut f);
    f.step();
    collect(&mut f);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    f.step();
    assert_eq!(f.field("result"), "42");
    collect(&mut f);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn cancellation_releases_captured_objects() {
    let mut f = Fixture::new();
    let drops = install_token_scenario(&mut f);
    f.step();
    assert_eq!(f.eval("(scenario/cancel!)").unwrap(), SteelVal::BoolV(true));
    collect(&mut f);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn consuming_each_suspension_prevents_replay_and_ids_never_wrap() {
    let mut f = Fixture::new();
    f.eval(
        r#"
        (define (experiment)
          (let loop ((n 1000))
            (if (= n 0) 42 (begin (scenario/sleep! 0) (loop (- n 1))))))
        (scenario/start! experiment)
    "#,
    )
    .unwrap();
    let mut previous = f.step();
    for _ in 0..1000 {
        let current = f.step();
        assert!(!f.runtime.run(&mut f.engine, previous, Instant::now()));
        previous = current;
    }
    assert_eq!(f.field("result"), "42");
    with_registry(|registry| {
        registry.last_suspension = u64::MAX;
        Ok(())
    })
    .unwrap();
    f.eval("(scenario/start! experiment)").unwrap();
    f.step();
    assert!(f.field("error").contains("Suspension IDs exhausted"));
    with_registry(|registry| {
        registry.last_scenario = u64::MAX;
        Ok(())
    })
    .unwrap();
    assert!(
        f.eval("(scenario/start! experiment)")
            .unwrap_err()
            .contains("Scenario IDs exhausted")
    );
}
