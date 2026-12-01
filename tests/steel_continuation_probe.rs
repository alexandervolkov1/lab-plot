#![forbid(unsafe_code)]

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use steel::RootedSteelVal;
use steel::rvals::{Custom, SteelVal};
use steel::steel_vm::{engine::Engine, register_fn::RegisterFn};

const PROBE: &str = r#"
    (define probe-return (box #f))

    (define (probe-clear!)
      (set-box! probe-return #f))

    (define (probe-return! message)
      (let ((exit (unbox probe-return)))
        (probe-clear!)
        (if exit (exit message) (error "yield outside probe"))))

    (define (probe-run thunk)
      (call/cc
        (lambda (exit)
          (set-box! probe-return exit)
          (let ((result (thunk)))
            (probe-return! (list 'done result))))))

    (define (yield!)
      (call-with-current-continuation
        (lambda (resume)
          (probe-return! (list 'yield resume)))))

    (define (probe-resume continuation)
      (probe-run (lambda () (continuation #false))))
"#;

fn eval(engine: &mut Engine, source: &'static str) -> SteelVal {
    engine.run(source).unwrap().pop().unwrap()
}

fn setup() -> Engine {
    let mut engine = Engine::new();
    eval(&mut engine, PROBE);
    engine
}

fn call(engine: &mut Engine, name: &str, args: Vec<SteelVal>) -> Result<SteelVal, String> {
    let proc = engine.extract_value(name).unwrap();
    engine
        .call_function_with_args(proc, args)
        .map_err(|error| error.to_string())
}

fn step(engine: &mut Engine, name: &str, arg: SteelVal) -> Result<SteelVal, String> {
    let result = call(engine, name, vec![arg]);
    if result.is_err() {
        // A VM error can bypass probe-return!.
        call(engine, "probe-clear!", vec![]).unwrap();
    }
    result
}

fn start(engine: &mut Engine, name: &str) -> Result<SteelVal, String> {
    let thunk = engine.extract_value(name).unwrap();
    step(engine, "probe-run", thunk)
}

fn resume(engine: &mut Engine, parked: RootedSteelVal) -> Result<SteelVal, String> {
    // Keep the parked stack rooted until this slice finishes, including on error.
    step(engine, "probe-resume", parked.value().clone())
}

fn payload(result: SteelVal, expected_tag: &str) -> SteelVal {
    let SteelVal::ListV(list) = result else {
        panic!("expected ({expected_tag} value), got {result}");
    };
    assert_eq!(list.len(), 2);
    assert!(matches!(&list[0], SteelVal::SymbolV(tag) if tag.as_str() == expected_tag));
    list[1].clone()
}

fn parked(result: SteelVal) -> RootedSteelVal {
    payload(result, "yield").as_rooted()
}

fn trace(engine: &mut Engine) -> Arc<Mutex<Vec<isize>>> {
    let values = Arc::new(Mutex::new(Vec::new()));
    let sink = values.clone();
    engine.register_fn("probe-effect!", move |value: isize| {
        sink.lock().unwrap().push(value);
    });
    values
}

#[test]
fn yields_twice_to_rust_and_resumes_mutable_local() {
    let mut engine = setup();
    let effects = trace(&mut engine);
    eval(
        &mut engine,
        r#"
        (define (experiment)
          (let ((x 10))
            (probe-effect! x)
            (yield!)
            (set! x (+ x 5))
            (probe-effect! x)
            (yield!)
            (probe-effect! (* x 2))
            (* x 2)))
        "#,
    );

    let first = parked(start(&mut engine, "experiment").unwrap());
    assert_eq!(*effects.lock().unwrap(), [10]);
    assert_eq!(eval(&mut engine, "(+ 3 4)"), SteelVal::IntV(7));

    let second = parked(resume(&mut engine, first).unwrap());
    assert_eq!(*effects.lock().unwrap(), [10, 15]);
    assert_eq!(eval(&mut engine, "(+ 4 5)"), SteelVal::IntV(9));

    let result = resume(&mut engine, second).unwrap();
    assert_eq!(payload(result, "done"), SteelVal::IntV(30));
    assert_eq!(*effects.lock().unwrap(), [10, 15, 30]);
}

#[test]
fn nested_recursive_context_sees_new_global_values_and_definitions() {
    let mut engine = setup();
    eval(
        &mut engine,
        r#"
        (define probe-global 1)
        (define (probe-transform x) x)
        (define (update-globals! value transform)
          (set! probe-global value)
          (set! probe-transform transform))
        (define (previous x) (+ x probe-global))
        (define (walk n x)
          (if (= n 0)
              (+ x (begin (yield!) (probe-transform probe-global)))
              (+ n (walk (- n 1) x))))
        (define (nested)
          (+ 100 (let ((x 10)) (walk 4 x))))
        "#,
    );
    let continuation = parked(start(&mut engine, "nested").unwrap());
    assert_eq!(
        eval(
            &mut engine,
            "(define (new-helper x) (* 3 x))
             (update-globals! 7 new-helper)
             (previous 8)"
        ),
        SteelVal::IntV(15)
    );
    assert_eq!(
        call(&mut engine, "previous", vec![SteelVal::IntV(9)]).unwrap(),
        SteelVal::IntV(16)
    );
    let result = resume(&mut engine, continuation).unwrap();
    assert_eq!(payload(result, "done"), SteelVal::IntV(141));
}

#[test]
fn earlier_compilation_can_cache_a_global_that_was_not_marked_mutable() {
    let mut engine = Engine::new();
    eval(
        &mut engine,
        "(define probe-global 1)
         (define (previous x) (+ x probe-global))",
    );
    assert_eq!(
        eval(&mut engine, "(set! probe-global 7) probe-global"),
        SteelVal::IntV(7)
    );
    assert_eq!(eval(&mut engine, "(previous 8)"), SteelVal::IntV(9));
}

struct DropProbe(Arc<AtomicUsize>);

impl Custom for DropProbe {}

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn install_drop_probe(engine: &mut Engine) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    engine.register_fn("probe-token", move || DropProbe(observed.clone()));
    count
}

fn collect_with_churn(engine: &mut Engine) {
    eval(engine, "(#%gc-collect)");
    // Steel can defer releasing dead heap slots until they are reused.
    assert_eq!(
        eval(
            engine,
            "(let loop ((n 300000))
               (if (= n 0) #t (begin (box n) (loop (- n 1)))))"
        ),
        SteelVal::BoolV(true)
    );
    eval(engine, "(#%gc-collect)");
}

#[test]
fn rooted_stack_and_heap_survive_collection() {
    let mut engine = setup();
    let drops = install_drop_probe(&mut engine);
    eval(
        &mut engine,
        "(define (verify cell)
           (yield!)
           (if (unbox cell) 30 0))
         (define (experiment)
           (+ 12 (verify (box (probe-token)))))",
    );

    let continuation = parked(start(&mut engine, "experiment").unwrap());
    collect_with_churn(&mut engine);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let result = resume(&mut engine, continuation).unwrap();
    assert_eq!(payload(result, "done"), SteelVal::IntV(42));
}

#[test]
fn cancellation_releases_captured_heap_even_with_a_plain_clone() {
    let mut engine = setup();
    let drops = install_drop_probe(&mut engine);
    eval(
        &mut engine,
        "(define (cancellable)
           (let ((cell (box (probe-token))))
             (yield!)
             (unbox cell)))
         (define (replacement)
           (yield!)
           42)",
    );
    let continuation = parked(start(&mut engine, "cancellable").unwrap());
    let unrooted = continuation.value().clone();
    drop(continuation);
    collect_with_churn(&mut engine);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    // The Rust value itself survived, but resuming it could access a dead box.
    assert!(matches!(unrooted, SteelVal::CustomStruct(_)));

    let continuation = parked(start(&mut engine, "replacement").unwrap());
    let result = resume(&mut engine, continuation).unwrap();
    assert_eq!(payload(result, "done"), SteelVal::IntV(42));
}

#[test]
fn errors_in_each_phase_leave_the_engine_usable_and_release_the_parked_stack() {
    let mut engine = setup();
    let drops = install_drop_probe(&mut engine);
    eval(
        &mut engine,
        "(define (before-yield) (error \"before yield\"))
         (define (after-yield)
           (let ((cell (box (probe-token))))
             (yield!)
             (if (unbox cell) (error \"after yield\") 0)))",
    );
    assert!(
        start(&mut engine, "before-yield")
            .unwrap_err()
            .contains("before yield")
    );
    let continuation = parked(start(&mut engine, "after-yield").unwrap());
    assert!(
        engine
            .run("(error \"independent REPL error\")")
            .unwrap_err()
            .to_string()
            .contains("independent REPL error")
    );
    assert!(
        resume(&mut engine, continuation)
            .unwrap_err()
            .contains("after yield")
    );
    assert_eq!(eval(&mut engine, "(+ 1 2)"), SteelVal::IntV(3));
    collect_with_churn(&mut engine);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn replaying_one_continuation_repeats_only_the_remaining_effects() {
    let mut engine = setup();
    let effects = trace(&mut engine);
    eval(
        &mut engine,
        "(define (experiment)
           (probe-effect! 1)
           (yield!)
           (probe-effect! 2)
           30)",
    );
    let continuation = parked(start(&mut engine, "experiment").unwrap());
    let duplicate = continuation.value().as_rooted();
    for next in [continuation, duplicate] {
        let result = resume(&mut engine, next).unwrap();
        assert_eq!(payload(result, "done"), SteelVal::IntV(30));
    }
    assert_eq!(*effects.lock().unwrap(), [1, 2, 2]);
}

#[test]
fn two_parked_computations_keep_independent_locals() {
    let mut engine = setup();
    eval(
        &mut engine,
        "(define (experiment start)
           (let ((x start))
             (yield!)
             (set! x (+ x 5))
             (yield!)
             (* x 2)))
         (define (first) (experiment 10))
         (define (second) (experiment 20))",
    );
    let first = parked(start(&mut engine, "first").unwrap());
    let second = parked(start(&mut engine, "second").unwrap());
    let first = parked(resume(&mut engine, first).unwrap());
    let second = parked(resume(&mut engine, second).unwrap());
    assert_eq!(
        payload(resume(&mut engine, second).unwrap(), "done"),
        SteelVal::IntV(50)
    );
    assert_eq!(
        payload(resume(&mut engine, first).unwrap(), "done"),
        SteelVal::IntV(30)
    );
}

#[test]
fn native_continuation_call_returns_its_argument_without_running_the_suffix() {
    let mut engine = setup();
    let effects = trace(&mut engine);
    eval(
        &mut engine,
        "(define (raw-yield)
           (#%prim.call/cc (lambda (k) (probe-return! (list 'yield k)))))
         (define (experiment)
           (raw-yield)
           (probe-effect! 2)
           3)",
    );
    let continuation = parked(start(&mut engine, "experiment").unwrap());
    assert!(matches!(
        continuation.value(),
        SteelVal::ContinuationFunction(_)
    ));
    let result = engine
        .call_function_with_args(continuation.value().clone(), vec![SteelVal::IntV(37)])
        .unwrap();
    assert_eq!(result, SteelVal::IntV(37));
    assert!(effects.lock().unwrap().is_empty());
}

#[test]
fn standard_library_reset_and_shift_also_return_to_rust() {
    let mut engine = Engine::new();
    eval(
        &mut engine,
        "(define (delimited-yield)
           (*shift (lambda (resume) (list 'yield resume))))
         (define (experiment)
           (*reset (lambda ()
             (let ((x 10))
               (delimited-yield)
               (set! x (+ x 5))
               (delimited-yield)
               (list 'done (* x 2))))))",
    );
    let first = payload(call(&mut engine, "experiment", vec![]).unwrap(), "yield").as_rooted();
    assert_eq!(eval(&mut engine, "(+ 3 4)"), SteelVal::IntV(7));
    let second = engine
        .call_function_with_args(first.value().clone(), vec![SteelVal::BoolV(false)])
        .unwrap();
    let second = payload(second, "yield").as_rooted();
    assert_eq!(eval(&mut engine, "(+ 4 5)"), SteelVal::IntV(9));
    let result = engine
        .call_function_with_args(second.value().clone(), vec![SteelVal::BoolV(false)])
        .unwrap();
    assert_eq!(payload(result, "done"), SteelVal::IntV(30));
}

#[test]
fn standard_library_reset_leaves_its_meta_continuation_on_error() {
    let mut engine = Engine::new();
    eval(
        &mut engine,
        "(define original-meta (get-tls *meta-continuation*))
         (define (delimited-error)
           (*reset (lambda () (error \"inside reset\"))))",
    );
    assert!(
        call(&mut engine, "delimited-error", vec![])
            .unwrap_err()
            .contains("inside reset")
    );
    assert_eq!(
        eval(
            &mut engine,
            "(eq? original-meta (get-tls *meta-continuation*))"
        ),
        SteelVal::BoolV(false)
    );
}

#[test]
fn iterator_generator_yields_at_lexical_step_boundaries() {
    let mut engine = Engine::new();
    eval(
        &mut engine,
        "(require \"steel/iterators\")
         (define/generator (experiment x)
           (yield x)
           (set! x (+ x 5))
           (yield x)
           (yield (* x 2)))
         (define generator (experiment 10))
         (define (advance) (iter-next generator))",
    );
    for (expected, independent, independent_result) in [(10, "(+ 3 4)", 7), (15, "(+ 4 5)", 9)] {
        assert_eq!(
            call(&mut engine, "advance", vec![]).unwrap(),
            SteelVal::IntV(expected)
        );
        assert_eq!(
            eval(&mut engine, independent),
            SteelVal::IntV(independent_result)
        );
    }
    assert_eq!(
        call(&mut engine, "advance", vec![]).unwrap(),
        SteelVal::IntV(30)
    );
    assert_eq!(
        eval(&mut engine, "(eq? (advance) ITERATOR-FINISHED)"),
        SteelVal::BoolV(true)
    );
}
