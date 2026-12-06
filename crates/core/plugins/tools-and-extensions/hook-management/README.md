# CodeAgent declarative Hooks

[中文](README.zh.md)

This crate owns declarative hook configuration, matching, execution, merging, and generation/session cleanup. Public ports and typed events live in `hook-management-contracts`. It does not mount HTTP routes or own the agent/tool/approval call sites.

## Execution and ownership boundaries

- Disposing a registration advances its scope generation only when live entries are removed. An old disposer cannot remove a replacement registration.
- Settings snapshots and runtime registrations have separate lifecycles.
- For compatibility with the original plugin and the design baseline, ordinary `async:true` commands intentionally ignore handler timeout and the foreground request deadline. Session end and plugin retirement still cancel them and reclaim process resources. `asyncRewake` remains timeout-bounded. MR49-002 is retained as a documented design choice, not implemented as a behavior change.
- A child may close stdin without reading it. BrokenPipe on write/shutdown does not override its exit status or stdout/stderr.
- Each environment producer writes to an invocation-owned staging file seeded from committed session state. Only successfully decoded, authorized output is atomically committed. Failure/cancellation drops staging. The child-visible ENV_FILE path is intentionally invocation-local.
- Unix environment reads use O_NOFOLLOW and O_NONBLOCK, then validate the opened descriptor as a regular file.
- Settings parsing and the source digest use the same captured bytes. Revalidation checks the current file against that digest. An unbound pin may be bound by the trusted session registrar; an already-bound pin cannot be rebound to another session.
- Rewrites are evaluated in completion order against original tool input before their net patch is encoded. Object deletion followed by recreation must not inherit deleted original members.
- HTTP response bodies prefer complete JSON documents and retain the legacy final-nonempty-line JSON fallback required by the design. Command output keeps its original final-nonempty-line protocol.
- Notification retirement closes the generation permanently under the same lock that protects all writes.

## Checks

`cargo test -p codeagent-plugin-hook-management --locked --offline`

`cargo clippy -p codeagent-plugin-hook-management -p hook-management-contracts --all-targets --locked --offline -- -D warnings`

Use a toolchain satisfying dependency MSRVs. Settings integration is validated on Rust 1.100.1 without an MSRV override; Unix-only FIFO coverage requires Unix CI.

Normal changes to original tool input are not reported as competing-hook conflicts. Context spill completes before environment commit so an artifact failure cannot leave a failed invocation with committed environment changes.


## Reading declarative settings through the configuration plugin

Mount `SettingsPlugin` before Hooks. Hooks registers `hooks`, `disableAllHooks`, and `hook.sessionFrozenSnapshot` with the configuration service. It reads one workspace view with the five Hook sources in order (`User`, `Additional`, `Project`, `Local`, `Flag`). The configuration service owns file discovery and watching.

Hooks prepares session settings on `session.created` and `session.state_restored`. `session.closed` discards the session snapshot and resources.

Without a session ID, settings come from the CWD pool. With a session ID, the session's settings slot supplies the snapshot when the CWD matches. By default, configuration changes replace both the pool snapshot and its live session references. A session opened with `hook.sessionFrozenSnapshot=true` keeps the snapshot it started with. `session/reload` updates that session's settings from the pool. Runtime registrations are stored separately. Invalid configuration updates keep the previous valid snapshot.

The scope-aware tool adapter registers an owned producer for `tool.input.rewrite`, then applies the recorded decision through the `tool.execute.before` waterfall. See [declarative event compatibility](event-compatibility.zh.md) for the mappings and upstream contract gaps.
