## Context

需求见 `proposal.md`。本 change 同时修改契约仓和 CodeAgentCore，契约先行，Core 跟随新接口。

### 现状要点

- 会话有四个工作目录：`workspace.cwd`（运行时当前目录，`get_cwd`）、`session_cwd`（真实工作目录，只有 `change_cwd` 改）、`original_cwd`（创建目录，`get_create_cwd`）与 `session_project_dir`（数据目录，`get_session_data_dir`）。
- 契约 `SessionApi::change_cwd` 同时改 `workspace.cwd`、`session_cwd` 与 `session_project_dir`，文档标注 worktree 临时切换不得走它（`TODO(worktree-cwd)`）。
- 当前 Core 在 session 插件里放了 `SessionDirectoryLookup`，其 `change_worktree_cwd` 直接改 `Session` 的注册表条目；`session-worktree` 依赖该服务，回退路径还会调用 `SessionApi::change_cwd`。
- `session-worktree` 进入/退出用 `set_session_meta_detached` / `delete_session_meta_key_detached` 写 meta 且忽略结果；恢复监听器 `on_session_state_restored` 读 meta 后用侵入式方法改当前目录。

### 横切约定

- 契约仓改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-current-cwd\CodeAgentContracts`（分支 `feat/session-current-cwd`，PR CodeAgentContracts !171 已合入默认分支，合并提交 `89acd12`）；CodeAgentCore 在 worktree `.agents/worktrees/dsh-43fc0e23-5a2c`，`Cargo.lock` 指向契约默认分支提交 `89acd12`。
- 不修改 Cordis 实现；不修改 `SessionMeta` 的写入管线；日志不写本机绝对路径。
- 测试放在各 crate 的 `tests/` 目录；数字字面量带类型后缀；提交前执行 rustfmt、rustdoc 与 clippy 检查。

## Goals / Non-Goals

**Goals:**

- worktree 只经会话公开接口切换运行时当前目录，不直接改会话内部状态，不命名成 worktree 专用接口。
- worktree 进入/退出把 worktree 记录经 session-meta 的 `set_session_meta` / `delete_session_meta_key` 真实落盘与清理。
- 会话恢复时 worktree 按 meta 恢复运行时目录，目录缺失时回落原目录并清理 meta。

**Non-Goals:**

- 不改 `change_cwd`（`cd`）的迁移与写 cwd meta 行为。
- 不改 worktree 的 Git 创建/删除、hook、资产传播、逃逸守卫与 HTTP 路由。
- 不改会话事件作用域绑定规则（仍绑 `session_cwd`）。

## Decisions

### D1 契约新增通用接口 `SessionApi::change_current_cwd`

`change_current_cwd(session_id, target_dir) -> Result<PathBuf, SessionError>`：只更新 `workspace.cwd` 并返回变更前目录；不修改 `session_cwd`、`original_cwd`、`session_project_dir`，不迁移会话数据。带缺省实现返回 `SessionError::Internal("change_current_cwd is not supported")`，与 `get_create_cwd` 等可选能力约定一致，未跟进的实现方仍可编译。

### D2 Core 会话实现与侵入式入口清理

- `lifecycle.rs` 的固有方法改名为 `change_current_cwd`，行为保持只改 `workspace.cwd`；`impl SessionApi for Session` 转发该方法。
- 删除 `SessionDirectoryLookup::change_worktree_cwd`；`SessionDirectoryLookup` 只保留清理保护与归档互斥（`protect_from_cleanup` / `archive_gate`）。
- 删除 `SessionWorktreeHost::change_worktree_cwd` 与 `CordisWorktreeHost` 的 `directories` 注入；`session-worktree` 的 `switch_cwd` 只调用 `sessions.api.change_current_cwd`；默认计划移除 worktree 对 `SessionDirectoryLookup` 的依赖。

### D3 worktree meta 经 session-meta 落盘与恢复

- 进入：创建/传播完成后经 `change_current_cwd` 切换当前目录，再经 `set_session_meta` 写入 `(session-worktree, worktree)` 记录；meta 写入失败时用 `change_current_cwd` 切回原目录并返回 `Io` 错误，不置活跃、不发事件。
- 退出：`Keep` / `Remove` 均经 `delete_session_meta_key` 删除记录；删除失败记 warn（目录已不存在的记录在下次恢复时按缺失路径自愈）。
- 恢复：订阅 `SessionStateRestoredEvent`，从 meta 读记录（`session_id` 不匹配的 fork 副本忽略）；目录存在时经 `change_current_cwd` 恢复运行时目录并发布 `SessionWorktreeEnterPayload { restored: true }`，目录缺失时删除 meta 并回到 `original_cwd`。
- 关闭持久化的会话跳过错写与删除，与现有行为一致。

## 文件结构

| 仓库 | 文件 | 改动 |
| --- | --- | --- |
| CodeAgentContracts | `crates/context-management-contracts/src/session/session/api.rs` | 新增 `change_current_cwd` 缺省实现；文档移除 `TODO(worktree-cwd)` |
| CodeAgentContracts | `crates/context-management-contracts/src/session/session/types.rs` | `SessionDirectory::cwd` / `SessionContext` 文档改指 `change_current_cwd` |
| CodeAgentContracts | `CHANGELOG.md` | 待发布条目 |
| CodeAgentCore | `session-management/src/codeagent/session/lifecycle.rs` | `change_worktree_cwd` 改名 `change_current_cwd` 并补文档 |
| CodeAgentCore | `session-management/src/codeagent/session/session.rs` | `SessionApi` 转发表新增 `change_current_cwd` |
| CodeAgentCore | `session-management/src/plugin/codeagent/session.rs` | 删除 `SessionDirectoryLookup::change_worktree_cwd` |
| CodeAgentCore | `session-management/src/plugin/codeagent/session_worktree.rs` | 去除 `SessionDirectoryLookup` 依赖与 host 的 worktree cwd 方法 |
| CodeAgentCore | `session-management/src/codeagent/session_worktree/session_worktree.rs` | `switch_cwd` 调 `change_current_cwd`；meta 改用 `set_session_meta` / `delete_session_meta_key`，进入失败回滚 |
| CodeAgentCore | `bootstrap-plan/src/default_plan.rs` | 移除 worktree 对 `SessionDirectoryLookup` 的 requires |
| CodeAgentCore | `session-management/tests/unit/codeagent/session/lifecycle/tests.rs` | 改名并断言创建目录不变 |
| CodeAgentCore | `session-management/tests/integration/codeagent_session_worktree.rs` | 假会话实现 `change_current_cwd` |
| CodeAgentCore | `Cargo.lock` | 契约包指向合并后的默认分支提交 `89acd12` |

## Test Design

| 用例 | 验证点 |
| --- | --- |
| `only_cd_moves_the_real_directory` | `change_current_cwd` 改 `get_cwd`，不改 `session_cwd` 与 `get_create_cwd`；`change_cwd` 才改真实目录 |
| `temporary_cwd_keeps_session_data_in_the_original_project_across_resume` | 真实插件栈：进入 worktree 只改当前目录，数据目录与创建目录不变；重新打开按 meta 恢复 worktree 目录 |
| `create_propagate_restore_dirty_gate_keep_and_remove_worktree` | 进入经 `session-meta` 写入 meta、退出删除 meta；切目录失败不报告成功且保留原状态 |
| `restore_rehydrates_and_close_cleans_in_memory_guard_denies_escape` | 关闭后重新恢复从 meta 恢复运行时目录并发布 `restored=true` 事件 |
| `rejected_switch_cannot_report_success_or_remove_an_active_checkout` | `change_current_cwd` 拒绝时进入/退出失败且不发事件、不丢 meta |
| 静态检查 | 源码中不再出现 `change_worktree_cwd`；`SessionWorktreeHost` 不暴露 worktree 专用 cwd 方法 |

验证命令：`cargo test -p codeagent-plugin-session-management`、`cargo check --workspace --all-targets --locked`、`cargo fmt --check`、`cargo clippy -p codeagent-plugin-session-management --all-targets`、`cargo doc -p codeagent-plugin-session-management --no-deps`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
