# Working on lab-plot

## Scope and decisions

- Read [ARCHITECTURE.md](ARCHITECTURE.md) and [ROADMAP.md](ROADMAP.md) for context, then inspect the relevant implementation and tests. Treat code and tests as the source of truth for current behavior and report discrepancies.
- The user sets priorities, approves architecture and scope, and decides when to integrate. ChatGPT helps frame requirements, evaluate alternatives, and review designs. The coding agent implements the agreed scope, verifies it, and reports results and uncertainties.
- Discuss changes to architectural boundaries, public interfaces, concurrency, or failure semantics with the user before implementation. Explain the affected contracts and trade-offs, and obtain explicit approval. Keep unrelated refactors and unapproved architectural changes out of the patch.
- Preserve compatibility with lab-server's [public protocol on `master`](https://github.com/alexandervolkov1/lab-server/blob/master/docs/protocol.md) across TCP and WebSocket. Check the current server implementation and tests when touching the wire contract. Keep instrument I/O, signal processing, and output authority on the server. Preserve the single client session and Rust measurement path. Treat uncertain mutations as potentially executed and never retry them automatically.

## Git workflow

- Use a separate branch for significant work, based on the requested revision or the current `main`. Verify the base against `origin/main` and preserve the user's existing changes.
- Keep commits focused and inspect the diff, including `git diff --check`. Commit and publish when directed. Merge into `main` only with explicit user authorization. Use a fast-forward merge (`--ff-only`) when possible and discuss divergent history before proceeding. Force-push and rewriting published history require explicit permission.

## Verification and documentation

- Add a regression test for each bug fix, preferably through the affected public or integration path. Cover relevant timeout, loss, and ordering cases when changing the client or subscriptions. Use loopback fixtures, emulated I/O, or virtual instruments for automated checks and distinguish these from physical verification in the report.
- Run targeted checks and the applicable Cargo checks from the [README](README.md). Cap Rust test concurrency with `RUST_TEST_THREADS=2` (or `-- --test-threads=2`) for Steel and GUI suites, including Debug and Release runs. Concurrent Debug Steel Engine initialization can cause timeouts. GUI tests drive headless egui frames. The ignored WebSocket smoke test requires a separately started, hardware-free server.
- For cross-repository changes, consider the opt-in [server contract suite](tests/server_contract/Cargo.toml) with a sibling `lab-server` checkout and an absolute `CARGO_TARGET_DIR`. See the [test commands](docs/processing.md). Report the scope of verification and any skipped checks.
- Update the relevant user or API documentation when behavior changes. Update `ARCHITECTURE.md` for approved architectural changes and `ROADMAP.md` when priorities or milestones change. Keep both concise and link to detailed references. Editing `AGENTS.md` requires explicit user permission.
