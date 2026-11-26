# lab-plot roadmap

## Current state

- The desktop client uses one TCP or WebSocket session for protocol v1 commands and live subscriptions. Steel can discover signals and actions, read and write typed values, invoke device actions, bind curves, and manage server-side components and output authority through the server API.
- Ordered startup scripts and interactive commands share one Engine. The bundled Arduino script waits for readiness, configures the model, and starts plots. The GUI keeps processing frames while the Steel worker is occupied. [Example script](scripts/arduino-start.scm)
- The client suite uses loopback transports and headless egui frames. The opt-in server contract covers the Arduino driver with memory-backed I/O, the EMA/PID plot path, and output authority over TCP and WS. [Contract tests](tests/server_contract/src/processing.rs)
- Against lab-server `master`, `server_status` has no client request variant or Steel function. `ping` is available in Rust only. External experiment Save is reachable via `(lab/component! "{\"action\":\"save\"}")` without a dedicated helper, GUI action, or Save-specific contract test. SQLite recording and audit are server features. WSS needs an external TLS endpoint in front of the server's loopback WS listener. [Protocol](https://github.com/alexandervolkov1/lab-server/blob/master/docs/protocol.md) · [Diagnostics](https://github.com/alexandervolkov1/lab-server/blob/master/docs/server-status.md) · [Processing API](https://github.com/alexandervolkov1/lab-server/blob/master/docs/processing-api.md)

## Next steps

- Specify the experiment workflow in Steel, including waiting on measurement or server conditions and issuing ordered commands while the GUI remains responsive. Use a hardware-free scenario to define expected behavior under timeout, stream loss, and an uncertain mutation result.
- Review the socket worker's `ResponseUnavailable` classification for attempted component mutations alongside the bridge's `OutcomeUnknown` fallback. Keep the no-retry invariant. Discuss which compatibility gaps warrant first-class client APIs.

## Planned

- Support user-authored, repeatable Steel experiment sequences over the shared session. Keep measurement delivery in Rust and instrument and controller semantics in lab-server. Establish contract coverage for the agreed scenario behavior.

## Deferred

- Physical-instrument qualification is separate from the automated client contract. Dedicated server diagnostics, experiment Save controls, and recording or audit views are candidates pending prioritization.

## Open decisions

- Agree on how conditions observe values and freshness, how timeout, cancellation and stream loss affect a sequence, and whether interactive work can proceed while a scenario waits. The current worker runs one evaluation at a time. A mechanism for nonblocking scenario execution requires architectural approval.
- Decide which server diagnostics and experiment management operations belong in Steel or the GUI, and which warrant compatibility tests against `master`.
