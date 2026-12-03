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
- Steel exposes `lab/ping`, `lab/server-status`, and `lab/save!`. Contracts with lab-server v0.2.0 cover diagnostics and saving an external experiment over TCP and WebSocket. WSS needs an external TLS endpoint in front of the server's loopback WS listener. [Client diagnostics](README.md#диагностика-соединения-и-сервера) · [Saving experiments](docs/processing.md#saving-an-external-experiment)
- The Steel API has a reference and a project-local language server registry for Zed. A test compares the registry with the names installed in the Engine. [Steel API](docs/steel-api.md) · [Language server](docs/steel-lsp.md)
- A connected scenario binds to one Ready client session at registration and fails on session loss. The bridge guards request admission against session replacement. [Connected scenarios](docs/scenarios.md#connected-scenarios)
- The bundled Arduino experiment uses a connected scenario and rechecks PID incarnation and output authority generation after the hold. Virtual furnace tests cover live tuning, cancellation, lost replies, reconnects and headless logic with the root viewport marked minimized. [Arduino experiment](README.md#полный-эксперимент-на-виртуальной-печи)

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
11. **Server diagnostics and experiment Save (implemented).** Expose confirmed Steel operations and verify them against lab-server v0.2.0.

## Deferred

- Physical-instrument qualification is separate from the automated client contract. GUI diagnostics, experiment Save controls, and recording or audit views are candidates pending prioritization.

## Open decisions

- Agree on a separate contract before supporting equipment workflows across reconnects.
