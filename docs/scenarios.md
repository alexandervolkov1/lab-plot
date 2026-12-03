# Steel scenarios

The client runs one cooperative scenario on the same Steel Engine and worker
as the REPL, editor and Controls callbacks. Timer and measurement waits release the Engine.
The next slice resumes from the suspension point with its local variables
and unfinished expressions intact. Definitions and mutable globals are
shared with interactive code. In Steel 0.8.3, a global referenced by an already
compiled procedure can be treated as constant. Use a box or define a setter
when defining a global that must change across slices.

## API

| Function | Behavior |
| --- | --- |
| `(scenario/start! procedure)` | Schedules an independent call with zero arguments and returns a new integer ID. A second active scenario raises an error. |
| `(scenario/start-connected! procedure)` | Schedules the same call and captures the current Ready client session at registration. Returns an integer ID. Registration fails if the live client is not Ready. |
| `(scenario/sleep! milliseconds)` | Suspends the running scenario and returns Void on resume. The duration is a nonnegative exact integer in the Rust `u64` range, and the monotonic deadline must be representable. Zero yields to the scheduler. |
| `(scenario/wait-until! key predicate max-age-ms timeout-ms)` | Waits for the latest accepted measurement of a confirmed subscription to satisfy a one-argument predicate. Returns its original Integer, Float or Boolean. |
| `(scenario/status)` | Returns the current scenario status as an association list. |
| `(scenario/cancel!)` | Returns `#true` if it cancelled a Scheduled or Waiting scenario and `#false` otherwise. |

Both start functions register a pending start. The worker commits it after the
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
| `wait_kind` | `"timer"` or `"measurement"` while Waiting |
| `wait_key` | Signal key during a measurement wait |
| `result` | Bounded textual rendering of the value on completion |
| `error` | Bounded Steel error text on failure |

Scheduled enters Running when dispatched. Running can wait, complete or fail.
Waiting returns to Running when a result or error is ready and the worker is available.
Scheduled and Waiting can transition to Cancelled. Any terminal state allows a
new start. The most recent terminal state and its text, capped at 16 KiB, remain
visible until a new start. Automatic slices leave REPL and callback responses
to the interactive requests that produced them.

## Connected scenarios

Use `scenario/start-connected!` for work that belongs to one equipment
session. The captured session stays fixed through every slice and wait.
Reconnecting creates a new session even when the network address and
controller are the same. `scenario/start!` remains available for scripts
whose timers run independently of the connection.

Connection loss fails a connected scenario at a cooperative boundary.
A waiting scenario releases its continuation on the connection wakeup
without waiting for its timer deadline. The worker checks the session
before entering a slice or predicate and again when that call returns.
Scheme executes cooperatively. A running call must return or yield
before the worker can finish the scenario.

Every network request made by a connected slice, including requests from
nested procedures and measurement predicates, is admitted only on its
captured session. The bridge checks the session and enqueues the request
under one lock. A rejected request reports `NotSent`. A request already
admitted retains its normal result, including `OutcomeUnknown` after loss
of a mutation reply. Catching an exception in Scheme does not keep a
connected scenario alive after session loss. The terminal error retains
the first uncertainty observed by that scenario when the session is lost.

`lab/connect!` and `lab/disconnect!` are rejected from a connected slice
or predicate. REPL expressions and Controls callbacks run in their usual
context between slices. A cancellation accepted by the worker before
handling connection loss preserves Cancelled. Once published, a terminal
state is final. Failure and cancellation preserve already executed effects
and issue zero compensating commands.

## Controls

The system block in Controls shows the scenario ID, state, elapsed time,
and any wait kind, signal key or remaining duration. A terminal result or
error is shown when present. Elapsed time starts at scheduling and freezes
when the scenario reaches a terminal state. The GUI reads the worker's
latest Rust snapshot even while Steel is occupied. The block is outside
the user panel list returned by `ui/panels`.

**Cancel scenario** posts a request for the displayed scenario ID.
**Cancellation requested** means the worker still has to reach a cooperative
boundary. **Cancelled** confirms that it released the scheduled start or
parked continuation. A slice already running can finish before the request
takes effect, in which case its completion or failure is preserved. A
request for an earlier ID cannot cancel a later scenario. The button leaves
REPL history, server commands, subscriptions and already executed effects intact.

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

Calling either wait function outside a scenario is an error. An uncaught scenario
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

```scheme
(scenario/wait-until! "furnace1/sample_temperature"
  (lambda (temperature) (>= temperature 22.0))
  5000
  120000)
```

The key must be a nonempty string in the acknowledged subscription set at
registration. Pending subscriptions are unavailable. The wait reads the
latest accepted observation through the Rust bridge and issues zero network
requests. It checks an already available fresh observation and otherwise
waits for new state. It checks each selected sequence once per wait, even if
two values or their server timestamps are equal. Bursts can replace intermediate
observations, including transient threshold crossings and read errors.

`max-age-ms` must be a positive exact integer. The age is measured with
`Instant` from acceptance by `MeasurementStore`, excluding network transfer
and queue delay. It provides no guarantee of physical freshness. The original
server completion timestamp is preserved. Absence and stale data leave a
positive wait pending. A fresh read error becomes a wait error. Each predicate
and the eventual resumption recheck freshness and the current sequence before
using a true result. If observations arrive faster than the predicate and
resumption can finish, the wait can remain pending until timeout.

`timeout-ms` is a nonnegative exact integer. Both durations must fit `u64`
milliseconds. The deadline must fit Rust's monotonic clock. A positive timeout
starts at registration and includes time spent executing the predicate or
other Steel work. A zero timeout allows one check of a datum that is already
fresh at registration and still current when used. It returns an error if
that check cannot satisfy the wait.

The predicate must return a Boolean. Keep it short and free of side effects.
Predicates run serially on the shared Engine, so a long or blocking predicate
delays other Steel work. Nested waits and scenario starts from a predicate
raise an error. A false result leaves a positive wait pending. A predicate
error, non-Boolean result, read error, invalidated stream or timeout raises
a Scheme exception at the call site. A handler can catch it. An uncaught
exception marks the scenario Failed.

A wait binds to the connection and the period of the confirmed subscription.
Removal, including removal and re-addition between checks, ends that period.
Disconnect, reconnect, stream loss, stream closure and queue overflow
invalidate the wait. Timers started by `scenario/start!` remain connection independent.
For connected scenarios, session loss ends the scenario itself. Cancellation
leaves subscriptions intact. Measurement processing, plot updates and network
I/O continue on the Rust side. The worker reads current state after coalesced
notifications, so reaction is limited by the intake tick and Engine
availability. Use server and hardware protection for emergency responses.

### Virtual furnace demo

Start lab-server v0.2.0 with `examples/virtual-plant.toml`, which uses
`furnace1`, the thermal plant model and a bound PID named `loop`. Use a
loopback TCP or WebSocket connection. From the REPL, wait for a fresh PID
proposal, read the component revision and explicitly enter Auto on the
virtual server.

```scheme
(lab/connect! "127.0.0.1:7240")
;; After Ready, confirm lab/get on "processing/loop/output" returns a value.
(define (demo-field record key) (cadr (assoc key record)))
(lab/controller-state! "loop" "auto" (demo-field (lab/components) "revision"))
```

Load [scenario-thermal-demo.scm](../scripts/scenario-thermal-demo.scm) with
the editor or `--preload-script`. Loading creates the bound curve and the
Controls panel. **Start** subscribes to sample temperature and power and schedules the
experiment. It sets `35 °C`, waits up to two minutes for `22 °C`, holds for
five seconds and sets `25 °C`. The bound readouts show sample temperature and
power. The system block shows progress and the caught wait error or measured
result. **Cancel scenario** drops the pending wait and preserves the last
acknowledged configuration. Auto activation remains a separate operator command.
The demo uses `scenario/start-connected!` to bind the run to the current
Ready session. Losing that session during the wait or hold fails the run.
A replacement session receives no final setpoint from the failed run.
The server retains the last acknowledged setpoint.

The opt-in tests start virtual-only lab-server processes on ephemeral ports.
The measurement-wait test drives a minimized headless application over TCP
and WebSocket. The demo regression uses the registered **Start** button, drops
the TCP session during the hold and reconnects to a second server over WebSocket.

```powershell
$env:RUST_TEST_THREADS = '2'
$env:LAB_PLOT_VIRTUAL_SERVER_EXE = (Resolve-Path ../lab-server/target/debug/lab-server.exe).Path
cargo test --locked --bin lab-plot thermal_measurement_wait_retunes_auto_over_tcp_and_websocket -- --ignored
cargo test --locked --bin lab-plot thermal_demo_start_stops_on_session_loss_during_hold -- --ignored
```

The reconnect regressions run the bundled Arduino experiment to check that
session loss prevents the cooling setpoint from reaching the replacement
session. A separate run substitutes `scenario/start!` in a test copy to
reproduce the independent scenario's write after reconnecting. The virtual
sample starts warm to reach the temperature condition quickly. Both runs
use the script's 30-second hold and original setpoints.

```powershell
cargo test --locked --bin lab-plot arduino_timer_reconnect -- --ignored --nocapture
```
