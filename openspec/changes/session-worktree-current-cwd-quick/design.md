## Context

需求见 `proposal.md`。本 change 同时修改契约仓和 CodeAgentCore，契约先行，Core 跟随新接口。

### 现状要点

- 会话有四个工作目录：`workspace.cwd`（运行时当前目录，`get_cwd`）、`session_cwd`（真实工作目录，只有 `change_cwd` 改）、`original_cwd`（创建目录，`get_create_cwd`）与 `session_project_dir`（数据目录，`get_session_data_dir`）。
- 契约 `SessionApi::change_cwd` 同时改 `workspace.cwd`、`session_cwd` 与 `session_project_dir`，文档标注 worktree 临时切换不得走它（`TODO(worktree-cwd)`）。
- 当前 Core 在 session 插件里放了 `SessionDirectoryLookup`，其 `change_worktree_cwd` 直接改 `Session` 的注册表条目；`session-worktree` 依赖该服务，回退路径还会调用 `SessionApi::change_cwd`。
- `session-worktree` 进入/退出用 `set_session_meta_detached` / `delete_session_meta_key_detached` 写 meta 且忽略结果；恢复监听器 `on_session_state_restored` 读 meta 后用侵入式方法改当前目录。

### 横切约定

- 契约仓改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-current-cwd\CodeAgentContracts`（分支 `feat/session-current-cwd`，PR CodeAgentContracts !171 已合入默认分支，合并提交 `89acd12`；后续 PR !173 新增 `get_session_cwd`，合并提交 `b7a0465`）；CodeAgentCore 在 worktree `.agents/worktrees/dsh-43fc0e23-5a2c`，`Cargo.lock` 指向契约默认分支提交 `b7a0465`。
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

### D4 通过 `get_session_cwd` 读取真实工作目录

真实黑盒验证暴露：worktree 进入后产生消息时，`session-meta-cwd` 的 `message/created` 监听会按 `get_cwd`（运行时当前目录，此时为 worktree 路径）覆盖 `cwd` 元数据，导致退出 worktree 后重启仍恢复到 worktree。

修复：契约 `SessionApi` 新增带缺省实现的 `get_session_cwd`（`SessionContext::session_cwd`），Core 由 `Session::get_session_cwd` 实现（登记值为空时回退当前目录缺省规则）；`session-meta-cwd` 的 `record_current_cwd` 改用 `get_session_cwd` 写 `cwd` 元数据。`cd` 更新 `session_cwd` 并写新目录；worktree 的 `change_current_cwd` 只改 `workspace.cwd`，消息事件触发的补写读到的仍是真实目录，不会污染持久 `cwd` 事实，退出 worktree 后关闭重开停留在真实目录。

## 文件结构

| 仓库 | 文件 | 改动 |
| --- | --- | --- |
| CodeAgentContracts | `crates/context-management-contracts/src/session/session/api.rs` | 新增 `change_current_cwd` 与 `get_session_cwd` 缺省实现；文档移除 `TODO(worktree-cwd)` |
| CodeAgentContracts | `crates/context-management-contracts/src/session/session/types.rs` | `SessionDirectory::cwd` / `SessionContext` 文档改指 `change_current_cwd` / `get_session_cwd` |
| CodeAgentContracts | `CHANGELOG.md` | 待发布条目 |
| CodeAgentCore | `session-management/src/codeagent/session/lifecycle.rs` | `change_worktree_cwd` 改名 `change_current_cwd` 并补文档；新增 `get_session_cwd` 读取真实工作目录 |
| CodeAgentCore | `session-management/src/codeagent/session/session.rs` | `SessionApi` 转发表新增 `change_current_cwd` 与 `get_session_cwd` |
| CodeAgentCore | `session-management/src/plugin/codeagent/session.rs` | 删除 `SessionDirectoryLookup::change_worktree_cwd` |
| CodeAgentCore | `session-management/src/plugin/codeagent/session_worktree.rs` | 去除 `SessionDirectoryLookup` 依赖与 host 的 worktree cwd 方法 |
| CodeAgentCore | `session-management/src/codeagent/session_worktree/session_worktree.rs` | `switch_cwd` 调 `change_current_cwd`；meta 改用 `set_session_meta` / `delete_session_meta_key`，进入失败回滚 |
| CodeAgentCore | `session-management/src/codeagent/session_meta_cwd/session_meta_cwd.rs` | `record_current_cwd` 改用 `get_session_cwd` 读取真实工作目录，不写 worktree 临时路径 |
| CodeAgentCore | `bootstrap-plan/src/default_plan.rs` | 移除 worktree 对 `SessionDirectoryLookup` 的 requires |
| CodeAgentCore | `session-management/tests/unit/codeagent/session/lifecycle/tests.rs` | 改名并断言创建目录不变；断言 `get_session_cwd` 只在 `cd` 变化 |
| CodeAgentCore | `session-management/tests/support/session_meta_cwd.rs` | 假会话区分 `cwd` 与 `session_cwd`，实现 `get_session_cwd` / `change_current_cwd` |
| CodeAgentCore | `session-management/tests/unit/codeagent/session_meta_cwd/tests.rs` | 临时运行时目录切换后消息事件不覆盖 cwd 元数据 |
| CodeAgentCore | `session-management/tests/integration/codeagent_session_worktree.rs` | 假会话实现 `change_current_cwd`；真实插件栈覆盖 worktree 消息不污染 cwd 元数据、cd 与 worktree 进出恢复 |
| CodeAgentCore | `Cargo.lock` | 契约包指向契约默认分支提交 `b7a0465` |

## Test Design

| 用例 | 验证点 |
| --- | --- |
| `only_cd_moves_the_real_directory` | `change_current_cwd` 改 `get_cwd`，不改 `session_cwd` 与 `get_create_cwd`；`change_cwd` 才改真实目录 |
| `temporary_cwd_keeps_session_data_in_the_original_project_across_resume` | 真实插件栈：进入 worktree 只改当前目录，数据目录与创建目录不变；重新打开按 meta 恢复 worktree 目录 |
| `create_propagate_restore_dirty_gate_keep_and_remove_worktree` | 进入经 `session-meta` 写入 meta、退出删除 meta；切目录失败不报告成功且保留原状态 |
| `restore_rehydrates_and_close_cleans_in_memory_guard_denies_escape` | 关闭后重新恢复从 meta 恢复运行时目录并发布 `restored=true` 事件 |
| `rejected_switch_cannot_report_success_or_remove_an_active_checkout` | `change_current_cwd` 拒绝时进入/退出失败且不发事件、不丢 meta |
| `worktree_messages_do_not_corrupt_persisted_cwd_metadata` | 真实插件栈：worktree 内/退出后消息不覆盖 `cwd` 元数据；退出 keep 后重新打开仍在原目录 |
| `cd_and_worktree_keep_real_and_runtime_directories_separate_across_resume` | 真实插件栈：`cd` 改真实/创建/数据目录，worktree 只改运行时目录；重开按 meta 恢复 worktree，退出后重开停在 B，再 `cd` 回 A 正确迁移 |
| `a_message_does_not_overwrite_an_existing_cwd_record` | 已有 `cwd` 记录时消息补写不覆盖 |
| 真实 Core 黑盒 | 启动真实 `codeagent` 进程：模型调用 `EnterWorktree` -> 转录写入 `session-worktree/worktree` 元数据 -> 重启按 meta 恢复 worktree -> HTTP exit keep -> 重启停在原目录 |
| 静态检查 | 源码中不再出现 `change_worktree_cwd`；`SessionWorktreeHost` 不暴露 worktree 专用 cwd 方法 |

验证命令：`cargo test -p codeagent-plugin-session-management`、`cargo check --workspace --all-targets --locked`、`cargo fmt --check`、`cargo clippy -p codeagent-plugin-session-management --all-targets`、`cargo doc -p codeagent-plugin-session-management --no-deps`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`。
