# Measurement intake without plot rendering

The Windows/Glow integration in eframe 0.37.0 can run `App::logic` without `App::ui` when the main window is minimized or a redraw is withheld. The former intake loop lived in `App::ui` and requested its next wakeup there. After the last such callback, incoming events accumulated without a consumer and eventually stopped the connection with `EventQueueOverflow`. A visible immediate child viewport such as Controls can cause eframe to keep running the parent UI. Closing or minimizing that child can therefore change whether the old intake loop runs.

The root `App::logic` now drives the existing ingestion loop, REPL completions, and connection shutdown. It requests another root callback after 50 ms, or immediately after draining a full batch of 256 events. eframe itself throttles wakeups for minimized Windows viewports. The existing transport worker, event ordering, bounded queue, and overflow handling stay in place. [Application](../src/main.rs) · [Integration](../src/integration.rs)

## Windows reproduction

1. Connect the native app to a loopback NDJSON fixture and acknowledge the ten thermal, EMA, and PID subscriptions listed in the regression test. Bind the signals to ten curves across three plot panes. A preload script can send one `lab/get` per second after subscribing so that the server can also observe reply delivery.
2. Leave the root visible initially and send one group of ten measurement frames per second. Minimize the root with REPL, Journal, and Controls hidden. Send a group every 100 ms to reproduce the failure quickly. The baseline stopped during this phase. Restore the window to see the overflow diagnostic.
3. Repeat with Controls visible and focused. To exercise history cost, first send groups of 200 measurements every 80 ms with the root visible. The 42-second warmup sent 105,000 observations and filled the ten histories to 100,000 retained points in total. Minimize and restore the root again.

The fixture emits synthetic observations for device and component keys. The nominal and accelerated rates are fixture rates. Actual Arduino and derived sampling depend on server configuration and input activity. The Arduino driver defaults to a one-second poll for the four device parameters in this test. Server dispatch can drain a group of source events and fan out derived observations before the client can consume them, so arrivals can cluster even when the mean rate is low. [Fixture keys and automated regression](../src/main.rs)

## Observed results

The Windows runs used native viewports and Win32 minimize and restore commands. Temporary aggregate counters sampled the worker queue and measured the interval and CPU time of client intake. UI timing covered the application callback, including plot construction, and excluded backend presentation.

| Run | Result | Peak queued events |
| --- | --- | ---: |
| Baseline, minimized with child windows hidden | The processed count froze at 34. At about 101 measurements/s, the connection stopped 9.9 s into the accelerated phase after a 3 s nominal phase. | 1,024 |
| Baseline, minimized with Controls visible and focused | Replies and observations still arrived. The visible child kept the parent UI running at intervals up to 117 ms in this run. | 21 |
| Baseline, ten full histories with Controls visible | The connection stayed ready. With full histories, measured intake took at most 0.26 ms per callback and the application UI took at most 56 ms per callback in this run. | 201 |
| Fixed, minimized with child windows hidden | No UI callback ran during the steady minimized period. Logic kept draining the queue with a maximum observed interval of 113 ms. The full 1,300-measurement accelerated phase completed, including 12 responses to `lab/get`. | 21 |
| Fixed, covered and inactive, then minimized | A separate window covered the root during 1,300 measurements at 100/s. After minimization, the fixture sent 1,120 measurements at 10/s over 112 s, then another 1,300 at 100/s. Replies continued throughout, and restore and shutdown completed. | 21 |
| Fixed, ten full histories with Controls visible | The warmup sustained about 2,500 observations/s in 200-frame writes. The connection stayed ready during the warmup, minimization, and restore. With full histories, measured intake took at most 0.31 ms per callback and the application UI took at most 23 ms per callback in this run. | 201 |

These are measurements from one Windows environment. A blocked application event loop or traffic exceeding the bounded intake capacity can still cause overflow. Longer queues and forced rendering while minimized would leave intake tied to the rendering callback. A separate intake thread would require new ownership and synchronization rules. The existing eframe logic callback addresses the reproduced failure within the current ownership model.

The headless regression sends 1,200 measurements in six batches while Steel waits for a confirmed response. It drives only the logic path and checks the latest observations, shared plot samples, retained history, response delivery, and shutdown. Existing TCP, WebSocket, and Integration regressions cover genuine queue overflow.
