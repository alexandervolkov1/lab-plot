# lab-plot roadmap

## Implemented for v0.2.0

- One TCP, WS or WSS client session carries protocol v1 commands and live subscriptions. Rust retains the latest accepted observations and updates plots through the root logic callback, including while redraws are withheld. [Architecture](ARCHITECTURE.md) · [Intake verification](docs/measurement-intake.md)
- Plot panes support collapse, curve moves that preserve history and per-curve colors. [Plot guide](docs/plots.md)
- Ordered startup scripts, the REPL, editor runs and programmable Controls share one Steel Engine. Controls supports callbacks, live readouts and Boolean indicators. [Controls guide](docs/control-panels.md) · [Steel API](docs/steel-api.md) · [Steel LSP registry](docs/steel-lsp.md)
- A single cooperative scenario can wait on a timer or a fresh observation from a confirmed subscription. Controls shows its state and offers cancellation. A connected scenario ends when its Ready session is lost. [Scenario guide](docs/scenarios.md)
- Steel can discover and manage server-side processing components, query diagnostics and save external experiment configurations. The Arduino PID panel reads descriptor policies to enable live setpoint and gain edits in Auto. [Processing guide](docs/processing.md)
- The full Arduino experiment uses a connected scenario and checks PID incarnation and output authority generation after the hold. Automated coverage uses loopback, memory-backed Arduino I/O, virtual furnaces and headless egui frames, including a minimized root viewport. [Arduino experiment](README.md#полный-эксперимент-на-виртуальной-печи) · [Server contracts](tests/server_contract/src)

## Release verification

- Run the full Debug and Release suites, the lab-server v0.2.0 contracts, the WebSocket smoke test and the opt-in virtual furnace tests at release. [Checks](README.md#проверки) · [Contract commands](docs/processing.md)
- Physical instrument qualification remains a separate stage. Automated runs cover client behavior with loopback transports, emulated I/O and virtual instruments.

## Future directions

- Continue evaluating general-purpose GUI views for server diagnostics, experiment Save, recording and audit. The Arduino experiment already includes script-specific diagnostics and Save controls.
- Agree on the session and output authority contract before supporting equipment workflows across reconnects.
