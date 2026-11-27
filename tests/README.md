# Core workspace acceptance

Platform plugin lifecycle and contract suites live in each L2 crate at `tests/plugin.rs` and `tests/contract.rs`; unit tests mirror source modules under `tests/unit/`. Executable integration tests and shared process fixtures live in `apps/codeagent-core/tests/`.

Run the repository gates before `cargo test --workspace --all-targets`. The SSOT directory inventory is `contracts/core-plugins.json`; seven reserved capabilities have no empty implementation crate.
