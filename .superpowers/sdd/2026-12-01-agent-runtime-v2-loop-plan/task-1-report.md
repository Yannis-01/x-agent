# Task 1 report

## Changed files

- Added execution and scheduling contract modules under `crates/core/contracts/core-contracts/src/execution_and_scheduling/`.
- Exported the module from `core-contracts/src/lib.rs`.
- Added serde support and defaults to existing typed IDs so runtime and loop contracts can round trip through JSON.
- Added `tests/execution_and_scheduling.rs` covering request JSON round trip and completed report cleanup release safety.

## Tests

`cargo test -p core-contracts --test execution_and_scheduling` passed with 2 tests.

## Commit

`cc5d9daf76acec3fed0b963e913d4130b4dccc68` (`feat: add execution and scheduling contracts`)

## Concerns

- Cargo.toml and Cargo.lock contain a pre-existing temporary local Cordis patch used for dependency resolution. They were intentionally not included in this commit and should remain uncommitted.
- Cargo emits one existing hidden glob re-export warning for the private `ids` module.

## Cleanup review

No temporary scripts, fixtures, snapshots, reports, backups, or caches were created by this task. The required report is retained as the task deliverable.

## Review fix

Added the asynchronous `LoopHandle::run(&mut self) -> LoopReport` method required by the runtime worker contract. This lets the runtime create a loop handle and consume its completed report without accessing loop context directly.

`cargo test -p core-contracts --test execution_and_scheduling` passed with 2 tests.
