## 1. 契约仓新增当前目录切换接口

文件与依据见 design.md D1 与文件结构表。契约改动在 worktree `D:\Files\CodeAgentContracts-worktrees\session-current-cwd\CodeAgentContracts`（分支 `feat/session-current-cwd`）。

- [x] 1.1 Implement 契约：`SessionApi::change_current_cwd` 缺省实现返回 `Internal("change_current_cwd is not supported")`，文档写明只改 `workspace.cwd`、不改 `session_cwd` / `original_cwd` / `session_project_dir`
- [x] 1.2 Docs 契约：更新 `api.rs` 与 `types.rs` 中 worktree 临时切换说明，移除 `TODO(worktree-cwd)`；`CHANGELOG.md` 补待发布条目
- [x] 1.3 Verify 契约：`rustfmt --edition 2024 --check` 改动文件、`cargo check -p context-management-contracts --all-targets --locked`
- [x] 1.4 提交契约分支并创建 PR（CodeAgentContracts !171，已合入默认分支，合并提交 `89acd12`）

## 2. Core 会话接口与侵入式入口清理

文件与依据见 design.md D2。

- [x] 2.1 Implement：`lifecycle.rs` 的 `change_worktree_cwd` 改名 `change_current_cwd`；`session.rs` 的 `impl SessionApi` 转发
- [x] 2.2 Implement：删除 `SessionDirectoryLookup::change_worktree_cwd` 与 worktree host/plugin 的 `change_worktree_cwd`、`SessionDirectoryLookup` 依赖
- [x] 2.3 Implement：bootstrap 默认计划移除 `SessionWorktreeService` 对 `SessionDirectoryLookup` 的 requires
- [x] 2.4 Update tests：`only_cd_moves_the_real_directory` 改名调用并断言创建目录不变；worktree 集成测试假会话实现 `change_current_cwd`

## 3. worktree meta 落盘与恢复

文件与依据见 design.md D3。

- [x] 3.1 Implement：进入 worktree 经 `set_session_meta` 写 meta，失败回滚当前目录并返回错误
- [x] 3.2 Implement：退出与失效清理经 `delete_session_meta_key`，失败记 warn
- [x] 3.3 Implement：恢复监听器按 meta 经 `change_current_cwd` 恢复运行时目录，缺失目录清理 meta 并回落原目录
- [x] 3.4 Update `Cargo.lock` 指向契约默认分支合并提交 `89acd12`（rebase 后上游 master 已适配同批带入的契约 !170）

## 4. 验证与提交

- [x] 4.1 Verify（rebase 到上游 master 3992838cb、契约刷新到 89acd12 后）：`cargo test -p codeagent-plugin-session-management --lib` 1301 通过 / 1 忽略；worktree 集成 13/14 通过（1 项为基线已知失败：`worktree_hooks_override_git_create_and_remove` 临时目录落在仓内被 `git resolve_repo` 当成当前仓库）；上游 !732 移除了 `codeagent-plugin-session-state` dev-dependency 但部分测试仍引用，集成目标编译需临时补回该 dev-dependency 才能跑（验证后已还原）；`cargo check -p codeagent-plugin-agent-runtime --all-targets --locked` 通过；`cargo check --workspace --all-targets --locked` 在基线已有的 `clients/agent-client-sdk/rust/src/gen/mod.rs` 缺失处阻断；改动文件 `rustfmt --edition 2024 --check`、`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py` 通过。测试进程需要使用工作区内 `TMP`/`TEMP`（沙箱拒绝在工作区外建临时目录）。
- [ ] 4.2 黑盒验证：启动真实 Core 进程验证进入/退出 worktree 与重启恢复（本次未执行；真实插件栈的 `temporary_cwd_keeps_session_data_in_the_original_project_across_resume` 已覆盖真实 session/transcript/meta/git/worktree 装配与重新打开恢复）。
- [x] 4.3 整理提交并推送 Core 分支、创建 PR（!741，标题 `[Feature] worktree 通过会话当前目录接口切换并落盘恢复元数据`）；契约 PR CodeAgentContracts !171 合入后已把 `Cargo.lock` 刷新到 `89acd12` 并更新分支。
