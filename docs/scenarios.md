# Steel scenarios

The client runs one cooperative scenario on the same Steel Engine and worker
as the REPL, editor and Controls callbacks. A timer releases the Engine.
The next slice resumes from the suspension point with its local variables
and unfinished expressions intact. Definitions and mutable globals are
shared with interactive code. In Steel 0.8.3, a global referenced by an already
compiled procedure can be treated as constant. Use a box or define a setter
when defining a global that must change across slices.

## API

| Function | Behavior |
| --- | --- |
| `(scenario/start! procedure)` | Schedules a call with zero arguments and returns a new integer ID. A second active scenario raises an error. |
| `(scenario/sleep! milliseconds)` | Suspends the running scenario and returns Void on resume. The duration is a nonnegative exact integer in the Rust `u64` range, and the monotonic deadline must be representable. Zero yields to the scheduler. |
| `(scenario/status)` | Returns the current scenario status as an association list. |
| `(scenario/cancel!)` | Returns `#true` if it cancelled a Scheduled or Waiting scenario and `#false` otherwise. |

`scenario/start!` registers a pending start. The worker commits it after the
containing REPL expression, file evaluation or callback succeeds, then
dispatches it at a worker boundary. An error in that evaluation cancels its
pending start and preserves prior side effects. Starts committed by startup
files become eligible for dispatch after the preload sequence. Steel checks
the arity of opaque callable wrappers when the scenario invokes them.

The status fields use string keys. Missing fields are represented by `()`.

| Field | Value |
| --- | --- |
| `id` | Integer scenario ID |
| `state` | `"idle"`, `"scheduled"`, `"running"`, `"waiting"`, `"completed"`, `"failed"` or `"cancelled"` |
| `wait_kind` | `"timer"` while Waiting |
| `result` | Bounded textual rendering of the value on completion |
| `error` | Bounded Steel error text on failure |

Scheduled enters Running when dispatched. Running can wait, complete or fail.
Waiting returns to Running once its timer is due and the worker is available.
Scheduled and Waiting can transition to Cancelled. Any terminal state allows a
new start. The most recent terminal state and its text, capped at 16 KiB, remain
visible until a new start. Automatic slices leave REPL and callback responses
to the interactive requests that produced them.

## Example

```scheme
(define (experiment!)
  (let ((x 10))
    (scenario/sleep! 5000)
    (set! x (+ x 5))
    (scenario/sleep! 3000)
    x))

(scenario/start! experiment!)
(scenario/status)
```

After both waits, the result field contains `"15"`. Load the
[scenario demo](../scripts/scenario-demo.scm) for Start, Status and Cancel
buttons in Controls. The demo uses local variables and timers.

## Scheduling and errors

The GUI admits one interactive request at a time. A request accepted while a
scenario slice is running occupies the same bounded slot and executes at a
worker boundary. If a timer and an interactive request are both ready, the
worker alternates between them. The timer guarantees a minimum delay.
The length of a running slice or interactive evaluation can postpone resume.
Shutdown wakes the worker when it is waiting for requests or a timer.

Calling `scenario/sleep!` outside a scenario is an error. An uncaught scenario
error produces Failed and releases the active computation. A REPL or callback
error while a scenario is Waiting applies to that interactive request.
Synchronous `lab/*` operations occupy the Engine until they return. Uncertain
mutations keep their existing error semantics and each slice is attempted once.
Cancellation takes effect at a cooperative boundary, preserves completed
effects and issues zero instrument commands. A slice that never returns or
yields can occupy the Engine indefinitely.

### Steel 0.8.3 control-flow limits

Ordinary `dynamic-wind` bodies can span a sleep. Steel invokes the exit thunk
on suspension and the entry thunk on resumption. Keep these thunks short and
non-throwing, and put sleep calls in the body. In a probe, an exception thrown
by an exit thunk during transfer reached Rust as Steel's internal
`cdr expects a non empty list` error. The runtime exposes the VM error.
Nested exception handlers in a scenario body remain in effect after resume.

Use user `call/cc` for local control flow within a slice. Re-entry with a
standard continuation into a parked, cancelled or different scenario is
rejected by a dynamic-wind entry guard. Arbitrary continuations spanning
slices or crossing between independent Engine calls, and Steel's raw
continuation primitives, are outside the supported contract. The scheduler
consumes each of its own continuations once.

## Measurement waits

This stage provides timer waits. Measurement-driven waits will require a
separate contract for freshness, read errors, timeouts and stream invalidation.
Measurement intake, plot updates and network I/O continue on their existing
Rust paths.
