# Cooperative execution with Steel 0.8.3

Steel 0.8.3 can suspend a computation at an explicit yield, return to Rust, and resume the computation in the same Engine after independent work. The probe preserves mutable locals, nested frames, and partially evaluated expressions. A fixed Scheme dispatcher around `call/cc` is the proposed starting point for a scheduler prototype.

The experiments use the project's pinned `steel-core = "=0.8.3"` on base commit `b713632b85d1a5f5fd2753aed82e1ecb20cd262e`. Each experiment uses one Engine on its test thread. The probe uses local Rust functions to observe effects and object destruction. The application and its network client are outside the probe. [Runnable Rust and Scheme probe](../../tests/steel_continuation_probe.rs)

## Starting, yielding, and resuming

1. Rust loads the Scheme definitions once and passes the scenario thunk to `probe-run` through `Engine::call_function_with_args`. The dispatcher captures a fresh exit continuation and stores it in a private box for this execution slice.
2. `yield!` captures the continuation of the scenario with `call-with-current-continuation`. It exits through the current dispatcher with `(yield continuation)`. Rust gets that value as an ordinary function result and roots the continuation before running any further Steel code.
3. Rust can evaluate REPL expressions or call functions in the same Engine during the wait. To continue, Rust passes the rooted value to the fixed `probe-resume` function. That function installs a fresh exit and calls the continuation in Scheme as `(continuation #false)`. The argument becomes the value of the suspended `yield!` expression.
4. The next yield returns a new continuation. On completion, the restored scenario looks up the current exit **after** its thunk returns and sends `(done value)` through that exit. This lookup ensures that completion uses the current Rust call's dispatcher even though the full continuation restored frames from an earlier slice.

The exit box is cleared before a normal yield or completion. When an unhandled Steel error bypasses the exit, Rust calls `probe-clear!` and preserves the error. The probe assumes serial entry and one active dispatch at a time. Scenario code runs until it reaches a cooperative exit, finishes, or raises an error.

## Experiment results

| Experiment | Observation |
| --- | --- |
| Two yields with a mutable local and Rust side effects | Rust regained control after both yields. Independent expressions returned `7` and `9` between slices. The scenario returned `30`. A registered Rust function recorded `[10, 15, 30]` in order, with one effect per slice. |
| Nested calls, `let`, recursion, and pending arithmetic | The resumed computation restored the nested frames and operands of unfinished additions and returned `141`. While it was suspended, the REPL defined a new function and assigned it to a mutable global alongside a new scalar value. Earlier code called through both REPL and Rust saw the updated value. The resumed scenario used the new function. |
| Late mutation of a previously compiled global | In an ordinary REPL, updating an initially constant global from `1` to `7` changed its top-level value to `7`. A previously compiled function still returned `9` for input `8`. A setter present during the first compilation kept the globals in the nested scenario mutable and observable across slices. |
| GC while suspended | A rooted continuation retained a boxed object in a nested frame across independent evaluation, 300,000 box allocations, and explicit `#%gc-collect` calls. The object was still live when the scenario resumed and returned `42`. |
| Cancellation and plain Rust clones | Dropping the root allowed GC and subsequent allocation churn to destroy the captured boxed object while a plain `SteelVal` clone remained live. The test did not invoke the stale clone. A new scenario suspended and resumed successfully in the same Engine. |
| Errors before yield, while waiting, and after resume | An error before the first yield reached Rust. An independent REPL error left the parked continuation resumable. An error after resume reached Rust, the captured object was later reclaimed, and the Engine remained usable. |
| Replaying a continuation | Resuming the same continuation twice returned `30` both times. The recorded effects were `[1, 2, 2]`. The prefix ran once and the suffix ran twice. |
| Two independently parked computations | Alternating resumes preserved independent mutable locals and yielded final results `50` and `30` in the tested finish order. Both computations shared the same Engine and its globals. |
| Direct Rust call of a raw continuation | The call returned its argument, `37`. The registered Rust effect in the scenario suffix did not run. |
| Library `*reset` and `*shift` | Each yield returned to Rust, independent REPL expressions ran between slices, and calling the returned resumption closures led to `30`. |
| Error inside library `*reset` | The error reached Rust, and the current TLS metacontinuation differed from its value before the call. |
| Iterator generator | Advancing a `define/generator` from Rust produced `10`, `15`, `30`, then `ITERATOR-FINISHED`. Independent REPL work ran between advances. The example uses an explicit final `yield` to emit the result. |

## Steel implementation details and limits

### Continuation representation and GC roots

In the standard Engine, `call/cc` and `call-with-current-continuation` expose the same callable Scheme `Continuation` struct. The wrapper captures dynamic-wind state and encloses the raw VM continuation. The internal `#%prim.call/cc` used for the diagnostic test exposes `SteelVal::ContinuationFunction`. See `scheme/modules/parameters.scm` and `steel_vm/vm.rs` in the installed Steel source.

Use `SteelVal::as_rooted()` when Rust takes ownership of a parked computation. The collector walks the stack and captures of a closed continuation reachable from a root. The test establishes that rooting suffices for the suspended context it exercises. A Rust clone can keep the outer value alive while its captured Steel heap objects become collectable. Keep the root on the Engine thread until the resume call returns, including its error path. Drop it on cancellation or after the consuming slice. If the slice yields again, root the new continuation before any further Steel evaluation. Clear the exit slot on every terminal path, since it can retain VM context on its own. Object destruction may be deferred until the collector reuses heap slots. See `values/closed.rs` in Steel 0.8.3.

### Invocation and replay

The raw continuation branch in `Engine::call_function_with_args` reaches `VmCore::call_cont_with_args`. It installs the saved VM state and pops the supplied value without running the restored instruction stream in that call. Invoke a fixed Scheme procedure through the Rust API and let Scheme execute `(continuation value)`. Keep the continuation internal to the worker. Prevent application-level replay by consuming each parked registration before dispatch and rejecting duplicate or stale resume events. The Steel value itself remains reusable, as the replay test shows. This policy covers scheduler-owned continuations. User code that captures and invokes its own continuations requires a separate contract.

### Delimited control, generators, and VM suspension

- Steel's library `*reset` and `*shift` implement delimited control in Scheme with `call/cc` and a TLS metacontinuation. The tested normal path works across Rust calls. A scheduler using these helpers would need to restore the prior metacontinuation when a VM error bypasses the normal exit. See `scheme/stdlib.scm`.
- `steel/iterators` implements `define/generator` by storing a closure for the rest of the generator body. Its macro recognizes lexical yield forms in that body. A normal call in a deeper stack frame does not become a yield point through this macro. See `scheme/modules/iterators.scm`.
- The VM's `ThreadStateController::suspend` follows a safepoint path that parks the executing thread. It keeps the in-flight Rust call occupied and cannot provide the worker handoff tested here. This conclusion comes from the source inspection of `steel_vm/vm.rs`.
- A state machine or continuation-passing transform could make yield states explicit for a restricted scenario language. It would have to preserve locals and evaluation order across its supported forms and prevent replay of a consumed state. No transform was implemented.

## Proposed integration

Keep the existing Steel worker and its single Engine. Start with one parked scenario and private typed start and resume requests in the serial worker loop. Give each active slice the same `busy` admission as REPL evaluations and panel callbacks. Release admission after a yield so independent requests and existing panel callbacks can run. Synchronous `lab/*` calls continue to occupy the worker until they return. A scenario that loops without yielding can likewise occupy the worker indefinitely.

Store the parked root with a scenario ID and a fresh suspension ID on the worker. Take the registration before calling the dispatcher. Completion and failure release it, and cancellation of a parked scenario discards it and invalidates pending resume events. A timer or observation event carries only Rust data and the corresponding IDs. Roots and Engine values stay on their owning thread.

Leave `MeasurementStore` with `Integration`. Agree separately on a bounded way to deliver eligible observations and invalidation events to the worker. Use the connection ID and sequence to identify new observations for a wait and reject observations from an invalidated stream. Evaluate any Steel predicate on the worker. Define freshness and handling of read errors with the wait contract. Preserve `OutcomeUnknown` as an uncertain mutation outcome. Never retry a mutation or a scenario slice automatically after that result. [Current architecture](../../ARCHITECTURE.md)

## Open questions

- Specify transitions for nested `dynamic-wind`, exception handlers, and user-captured continuations crossing a yield.
- Measure retained memory and collection behavior for deep or long-lived stacks and repeated suspension cycles. Establish practical bounds before supporting several parked scenarios.
- Decide how cancellation, deadlines, stream loss, read errors, and reconnects affect a wait. Specify whether the latest observation suffices when several samples arrive before the worker can run.
- Verify admission and fairness with real REPL and panel requests. Prototype the worker integration and check cleanup at shutdown. The current experiments exercise the Engine directly.

## Verification

```powershell
$env:RUST_TEST_THREADS = "2"
cargo test --locked --test steel_continuation_probe
cargo test --locked --release --test steel_continuation_probe
cargo fmt --check
cargo clippy --locked --test steel_continuation_probe -- -D warnings
git diff --check
```

All 12 tests passed in both Debug and Release. Formatting, targeted Clippy, and the whitespace check passed. The full application suite, server contract tests, and TCP/WS smoke tests were outside the research scope.
