## 1. 契约与服务槽（fs-occ-provider-p1）

文件: `crates/core/contracts/core-contracts/src/fs.rs`、`crates/core/contracts/core-services/src/base/file_system.rs`

- [x] 1.1 Add `FsLineRange`、`FsReadState`、`FsTextSlice` to `core_contracts::fs` — anchor: crates/core/contracts/core-contracts/src/fs.rs::FsReadState
- [x] 1.2 Rename `FsBackend` to `FileStore`, add model-driven / read-state / `direct_edit` methods, remove the four `fs/*` events — anchor: crates/core/contracts/core-services/src/base/file_system.rs::FileStore

## 2. 读取状态存储（fs-occ-provider-p1）

文件: `crates/core/plugins/infrastructure/fs/src/file_system/read_state.rs`（依据 `specs/fs-read-before-write/spec.md`）、`crates/core/plugins/infrastructure/fs/tests/unit/file_system/read_state.rs`

- [x] 2.1 Write unit tests for `ReadStateStore` (`ut_lru_evicts_the_oldest_entry`、`ut_record_after_end_session_is_ignored`、`ut_direct_edit_invalidates_every_session_for_the_target`) — anchor: crates/core/plugins/infrastructure/fs/tests/unit/file_system/read_state.rs::lru_evicts_the_oldest_entry
- [x] 2.2 Implement `ReadStateStore` (per-session LRU, generation, record, probe, invalidate) — anchor: crates/core/plugins/infrastructure/fs/src/file_system/read_state.rs::ReadStateStore

## 3. provider 行为（fs-occ-provider-p1）

文件: `crates/core/plugins/infrastructure/fs/src/file_system/text.rs`、`crates/core/plugins/infrastructure/fs/src/file_system/mutation.rs`、`crates/core/plugins/infrastructure/fs/src/plugin/file_system.rs`、`crates/core/plugins/infrastructure/fs/tests/fs_read_state.rs`、`crates/core/plugins/infrastructure/fs/tests/fs_paginated_read.rs`

- [x] 3.1 Write integration tests `fs_read_state.rs` and `fs_paginated_read.rs` (test names per design.md Test Design) — anchor: crates/core/plugins/infrastructure/fs/tests/fs_read_state.rs::write_without_read_is_rejected_and_leaves_the_file_untouched
- [x] 3.2 Implement `read_text_range` line window with byte-limit truncation — anchor: crates/core/plugins/infrastructure/fs/src/file_system/text.rs::read_text_range
- [x] 3.3 Implement `write_text_for` intent derivation with post-write baseline, and `direct_edit` with baseline invalidation — anchor: crates/core/plugins/infrastructure/fs/src/file_system/mutation.rs::write_text_for
- [x] 3.4 Wire `ReadStateStore` into `ManagedFileSystem`; implement `read_text_for`、`read_text_range_for`、`write_text_for`、`direct_edit`、`probe_read_state`、`record_read_state`、`end_session` — anchor: crates/core/plugins/infrastructure/fs/src/plugin/file_system.rs::ManagedFileSystem

## 4. 删除观测组件与客户端，组合根改持服务（fs-occ-provider-p1）

文件: `crates/core/plugins/infrastructure/fs/src/plugin/fs_observation_policy.rs`（删除）、`crates/core/plugins/infrastructure/fs/src/plugin.rs`、`crates/core/plugins/infrastructure/fs/src/lib.rs`、`crates/core/plugins/tools-and-extensions/tool-execution/src/file_system.rs`（删除）、`crates/core/plugins/tools-and-extensions/tool-execution/src/lib.rs`、`crates/core/plugins/tools-and-extensions/tool-execution/Cargo.toml`、`crates/core/bootstrap/src/models/session_ports.rs`、`crates/core/bootstrap/src/models.rs`、`crates/core/bootstrap/src/service/runtime_plugins/file_system.rs`、`crates/core/bootstrap/tests/unit/session_lifecycle/tests.rs`、`crates/core/bootstrap/tests/integration/file_system.rs`、`crates/core/plugins/infrastructure/fs/tests/plugin.rs`、`crates/core/plugins/infrastructure/fs/tests/fs_service_surface.rs`

- [x] 4.1 Remove `FsObservationPolicyPlugin` and its exports — anchor: crates/core/plugins/infrastructure/fs/src/plugin.rs
- [x] 4.2 Remove `FileSystemClient` from tool-execution — anchor: crates/core/plugins/tools-and-extensions/tool-execution/src/lib.rs
- [x] 4.3 Hold `FileSystemService` in `ServerState` and call `end_session` after archive / delete commit — anchor: crates/core/bootstrap/src/models/session_ports.rs::end_file_session
- [x] 4.4 Write integration tests `fs_service_surface.rs` (`sdv_probe_read_state_reports_nothing_before_and_a_complete_view_after_a_read`、`sdv_read_then_write_succeeds_without_any_event_listener`、`sdv_fenced_write_for_outside_the_writable_root_is_denied`、`sdv_fenced_direct_edit_outside_the_writable_root_is_denied`) — anchor: crates/core/plugins/infrastructure/fs/tests/fs_service_surface.rs::read_then_write_succeeds_without_any_event_listener
- [x] 4.5 Rewrite event-based cases in `fs/tests/plugin.rs` and bootstrap tests to the service API — anchor: crates/core/plugins/infrastructure/fs/tests/plugin.rs

## 5. 配置节迁移（fs-occ-provider-p1）

文件: `crates/core/contracts/core-contracts/src/config/file_system.rs`、`crates/core/contracts/core-contracts/src/config/profile.rs`、`crates/core/contracts/core-contracts/src/config/validation.rs`、`crates/core/bootstrap/src/service/runtime_plugins/file_system.rs`、`crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/configuration.rs`

- [x] 5.1 Write config tests (`sdv_fs_section_parses_at_the_top_level`、`sdv_former_core_primitives_key_is_rejected`、`sdv_relative_fs_cwd_is_rejected_with_its_field_path`、`sdv_read_state_limit_below_the_minimum_is_rejected`) — anchor: crates/core/plugins/infrastructure/configuration-and-feature-flags/tests/configuration.rs::fs_section_parses_at_the_top_level
- [x] 5.2 Replace `Profile.core_primitives` with top-level `Profile.fs` and `observation_policy` with `read_state` — anchor: crates/core/contracts/core-contracts/src/config/profile.rs::Profile
- [x] 5.3 Update validation field paths to `fs.*` — anchor: crates/core/contracts/core-contracts/src/config/validation.rs::validate

## 6. 文档（fs-occ-provider-p1）

文件: `docs/codeagent-architecture.md`

- [x] 6.1 Update the 内置文件系统 section: read state inside the provider, no fs events, `*_for` entry points, `fs.*` config keys — anchor: docs/codeagent-architecture.md
