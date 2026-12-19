## Why

当前 `session-worktree` 用 `SessionDirectoryLookup::change_worktree_cwd` 侵入会话插件内部直接改 `workspace.cwd`，绕过了会话对外接口；同时回退路径调用 `SessionApi::change_cwd` 会连带修改 `session_cwd` 与 `session_project_dir`。`change_worktree_cwd` 这个名字把通用会话能力绑定在 worktree 上。另外 worktree 写入记录走 `set_session_meta_detached` 并吞掉错误，进入 worktree 时未必真正经 session-meta 的 `set_session_meta` 落盘 meta 条目，恢复会话时也无从按 meta 恢复运行时目录。

## What Changes

- 契约仓（CodeAgentContracts，分支 `feat/session-current-cwd`，PR !171）：`SessionApi` 新增带缺省实现的 `change_current_cwd(session_id, target_dir)`，只改会话的当前工作目录（`workspace.cwd` / `get_cwd`）并返回旧目录，不改 `session_cwd`、`original_cwd` 与 `session_project_dir`；文档去掉 `TODO(worktree-cwd)`。
- 契约仓（CodeAgentContracts，分支 `feat/session-cwd-getters`，PR !173 已合入默认分支，合并提交 `b7a0465`）：`SessionApi` 新增带缺省实现的 `get_session_cwd`，读取 `SessionContext::session_cwd`（真实工作目录）；不随 worktree 的 `change_current_cwd` 改变。
- session-management：
  - `Session::change_worktree_cwd` 改为 `change_current_cwd` 并在 `impl SessionApi` 中转发；
  - 删除 `SessionDirectoryLookup::change_worktree_cwd` 与 worktree 对它的依赖/注入；
  - `session-worktree` 的运行时目录切换只调用 `SessionApi::change_current_cwd`；
  - 进入 worktree 经 `SessionMetaApi::set_session_meta` 写入 worktree meta 条目，失败时回滚当前目录并返回错误；退出/失效时经 `delete_session_meta_key` 删除条目；
  - 恢复会话继续订阅 `SessionStateRestoredEvent`，按 meta 中的 worktree 记录恢复运行时目录，目录不存在时删除 meta 并回到原目录；
  - `Session::get_session_cwd` 实现并在 `impl SessionApi` 中转发；
  - 修复 `session-meta-cwd` 的 cwd 记录来源：`record_current_cwd` 改用 `get_session_cwd` 读取真实工作目录，避免 worktree 临时运行时目录在消息事件里污染持久 `cwd` 元数据（退出 worktree 后重启仍被误恢复到 worktree）。
- 装配：bootstrap 计划移除 worktree 对 `SessionDirectoryLookup` 的依赖声明。

## Capabilities

### New Capabilities

- `session-worktree-runtime-cwd`：worktree 通过会话的运行时当前目录接口切换目录，meta 经 session-meta 的 `set_session_meta` 持久化并在会话恢复时按 meta 恢复。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- **涉及两个仓库。** 契约 PR CodeAgentContracts !171（合并提交 `89acd12`）与 !173（合并提交 `b7a0465`）已合入默认分支；Core 的 `Cargo.lock` 指向 `b7a0465`（上游 master 已适配同批带入的契约 !170）。
- **接口行为不变。** worktree 进出后 `get_cwd` 仍返回 worktree 路径，`session_cwd`、`get_create_cwd`、`get_session_data_dir` 与事件作用域保持不变。
- **测试。** session-management 单元/集成/插件测试与 bootstrap 计划检查；真实 Core 进程黑盒回归覆盖进入/退出 worktree、重启恢复与 `cd` 场景；提交前执行 rustfmt、rustdoc、clippy 与 `cargo check --workspace --all-targets --locked`。
