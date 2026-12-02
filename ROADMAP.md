# lab-plot roadmap

## Current state

- The desktop client uses one TCP or WebSocket session for protocol v1 commands and live subscriptions. Steel can discover signals and actions, read and write typed values, invoke device actions, bind curves, and manage server-side components and output authority through the server API.
- Ordered startup scripts and interactive commands share one Engine. The bundled Arduino script waits for readiness, configures the model, and starts plots. The GUI keeps processing frames while the Steel worker is occupied. [Example script](scripts/arduino-start.scm)
- Steel can create, rename, and remove plot panes, move curves with their history, and set or reset curve colors. The Arduino pane demo builds on the existing thermal curves. [Plot API and demo](docs/plots.md)
- Steel scripts can create programmable Controls panels and attach procedure callbacks in the single Engine. [Control panel API and demo](docs/control-panels.md)
- Measurement intake and request delivery run in the root logic callback, including while plot redraws are withheld. [Measurement intake verification](docs/measurement-intake.md)
- With lab-server v0.2.0, the Arduino PID panel uses parameter update policies to enable setpoint and gain edits in Auto. The controller retains output authority and manual power stays locked. [Processing guide](docs/processing.md)
- A single cooperative Steel scenario can run, suspend on a timer and resume within the shared Engine while REPL and Controls continue to work between slices. [Scenario API](docs/scenarios.md)
- A scenario can wait on the latest measurement of a confirmed subscription with a freshness limit and timeout. [Measurement waits](docs/scenarios.md#measurement-waits)
- Controls supports live readouts and Boolean lamps with freshness and availability states. Its system block shows scenario progress and submits cooperative cancellation by ID. [Live controls](docs/control-panels.md) · [Scenario controls](docs/scenarios.md#controls)
- The client suite uses loopback transports and headless egui frames. The opt-in server contract covers the Arduino driver with memory-backed I/O, the EMA/PID plot path, and live PID retuning on a virtual thermal plant over TCP and WS. [Contract tests](tests/server_contract/src)
- Against lab-server `master`, `server_status` has no client request variant or Steel function. `ping` is available in Rust only. External experiment Save is reachable via `(lab/component! "{\"action\":\"save\"}")` without a dedicated helper, GUI action, or Save-specific contract test. SQLite recording and audit are server features. WSS needs an external TLS endpoint in front of the server's loopback WS listener. [Protocol](https://github.com/alexandervolkov1/lab-server/blob/master/docs/protocol.md) · [Diagnostics](https://github.com/alexandervolkov1/lab-server/blob/master/docs/server-status.md) · [Processing API](https://github.com/alexandervolkov1/lab-server/blob/master/docs/processing-api.md)

## Priorities

1. **Dynamic plot panes and curve colors (implemented).** Provide pane layout and appearance controls in Steel while keeping one Rust curve store.
2. **Programmable control panels in a separate window (implemented).** Provide buttons, numbers, toggles, and text readouts.
3. **Calls to user-defined Steel functions from controls (implemented).** Dispatch serially and report outcomes to Controls and the REPL history.
4. **Consistent network failure semantics (implemented).** Classify missing replies consistently in the worker and bridge. Treat all component requests as potentially mutating and preserve the no-retry invariant.
5. **Current measurement store (implemented).** Retain the latest accepted observation per subscribed key, including read errors, with monotonic acceptance time and stream invalidation.
6. **Cooperative Steel continuation research (completed).** The pinned Engine can suspend and resume through a fixed Scheme dispatcher.
7. **Timer scenario runtime (implemented).** Support one scenario, cooperative timer waits, cancellation and serial admission with the REPL and Controls.
8. **Measurement-driven conditions (implemented).** Wait on current measurements with freshness, timeout and subscription-period checks.
9. **Scenario integration coverage (implemented).** Exercise experiment conditions, stream loss and uncertain mutations with virtual and loopback fixtures.
10. **Live indicators and scenario controls (implemented).** Bind readouts and Boolean lamps to confirmed observations and show or cancel the current scenario in Controls.
11. **Additional server APIs and stabilization.** Prioritize compatibility gaps and decide which need first-class APIs and integration coverage.

## Deferred

- Physical-instrument qualification is separate from the automated client contract. Dedicated server diagnostics, experiment Save controls, and recording or audit views are candidates pending prioritization.

## Open decisions

- Agree on a separate contract before supporting equipment workflows across reconnects.
- Decide which server diagnostics and experiment management operations belong in Steel or the GUI, and which warrant compatibility tests against `master`.
