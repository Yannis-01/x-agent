# `cd` / Worktree gitBranch 同步刷新任务

## 1. 定位与设计

- [x] 1.1 Locate：用真实 Core 复现并确认 `cd` 后分支元数据异步滞后、`cd` 响应缺 `gitBranch`；
- [x] 1.2 Locate：确认 Worktree 恢复时 `state-restored` 按原始目录异步探测与 Worktree 恢复的竞态；
- [x] 1.3 Design：新增 `cwd_change_sync` 并行事件 + 按会话串行 + `cd`/Worktree 等待同步订阅方 + `cd` 响应 waterfall（见 design.md）。

## 2. 契约与分支组件

- [x] 2.1 Contract：本地 `context-management-contracts` 新增 `SessionCwdChangeSyncEvent` 并补事件名断言；
- [x] 2.2 Core：`SessionMetaGitBranch` 加 per-session 串行锁，`refresh`/`record`/
  `refresh_if_absent` 串行且按值幂等，删除会话回收锁槽位；
- [x] 2.3 Plugin：`SessionMetaGitBranchPlugin` 订阅 `cwd_change_sync`；恢复监听改用 `SessionService::get_cwd`。

## 3. `cd` 与 Worktree 接线

- [x] 3.1 `CwdEventSink` 增加同步事件出口，`cd` 在异步 `cwd_change` 后 `parallel` 等待
  `cwd_change_sync` 订阅方；
- [x] 3.2 `SessionWorktreeHost` 增加同步事件出口，Worktree 目录切换同样先异步通知再等待同步订阅方；
- [x] 3.3 `session.cd` 响应改走 `session_json` + `post/session/get` waterfall；`parentType` 投影补齐。

## 4. 测试与验证

- [x] 4.1 Write tests：`session-management/tests/plugin/session_meta_gitbranch.rs` 真实插件栈覆盖
  `cd`、Worktree 进入/退出同步刷新与异步事件不回写；`codeagent_session_meta_cwd.rs` 覆盖同步订阅方
  被等待、订阅方失败不影响 `cd`；
- [x] 4.2 Write tests：`apps/server/tests/session_cd_gitbranch.rs` 真实 Core + TCP HTTP + JSONL 黑盒
  覆盖 `cd` 响应/立即查询、游离 HEAD、Worktree 进入/退出与重启恢复；
- [x] 4.3 Verify：`cargo test -p codeagent-core --test session_cd_gitbranch`、新增插件测试与
  `session-controller` cd 插件测试通过；`cargo fmt`、`rustdoc`、`clippy` 与仓库静态检查无新增问题；
- [x] 4.4 Verify：`openspec validate session-cd-gitbranch-quick --strict`；
- [x] 4.5 Ship：单 commit 提交（`[Bug]` 标题与 commit 模板），推送分支并更新 PR。
