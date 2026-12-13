# Tasks

## 1. 默认 Tokio worker 内存优化

文件: `crates/core/bootstrap/src/runtime.rs`（依据 `openspec/changes/runtime-worker-memory-p1/design.md::D1-1`）、`crates/core/bootstrap/tests/unit/runtime/tests.rs`（依据 `openspec/changes/runtime-worker-memory-p1/design.md::D1-2`）

- [x] 1.1 Write tests for the two-worker default and unchanged override/fallback rules; run the renamed default test before implementation and capture its expected failure — anchor: crates/core/bootstrap/tests/unit/runtime/tests.rs::worker_default_caps_at_two_and_floors_at_one
- [x] 1.2 Implement the two-worker default without changing environment override semantics; run core-bootstrap Release runtime tests — anchor: crates/core/bootstrap/src/runtime.rs::default_workers
- [x] 1.3 Build the final Release binary and save startup/dist/worker and 16-session concurrent A/B evidence under tmp/startup-memory; run final OpenSpec and relevant static checks — anchor: openspec/changes/runtime-worker-memory-p1/design.md

## Workflow follow-up

- Run independent phase review and project verification.
- Commit, push and create the independent GitCode PR.
