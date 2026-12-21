## Why

会话 `cd` 与 Worktree 切换后的 git 分支信息存在两处不一致：

- `cd` 成功后只在 `session/cwd_change` 事件里异步探测新目录分支，`cd` 返回时元数据仍可能是旧分支，紧接着的 `GET /session` 会读到旧值；事件订阅失败/延迟时用户看到的分支更新滞后。
- `session.cd` 响应里的 `session` 由 `wire_session` 固定投影，`gitBranch` 等由 `post/session/get` waterfall 补齐的字段恒缺省（即使元数据里已有值），与 `GET /session` 的同一会话对象不一致。
- Worktree 进入/退出与恢复也依赖异步事件刷新；恢复时 `session/state-restored` 按恢复载荷里的原始目录探测分支，而 Worktree 恢复监听把运行时目录切到 Worktree，两个异步写入可能竞态，最终 `gitBranch` 可能被回写成原始目录分支。

## What Changes

- 在本地 `context-management-contracts` 新增同步刷新事件 `SessionCwdChangeSyncEvent`（`session-management/session/cwd_change_sync`，载荷复用 `SessionCwdChangePayload`）；`cd` 与 Worktree 目录切换在发布原有异步 `cwd_change` 后，用 `parallel` 分发该事件并等待所有订阅方完成。业务方按需订阅：需要在操作返回前落盘/刷新事实的订阅同步事件，慢副作用继续订阅异步事件；新增业务方不需要修改 cwd/Worktree 或 bootstrap。
- `session-meta-gitbranch` 订阅 `cwd_change_sync`；对同一会话的分支刷新/写入加串行锁，并在会话删除时回收锁槽位；恢复事件改用会话当前运行时目录探测，避免与 Worktree 恢复竞态。
- `SessionCwdChangePayload` 新增 `kind: CwdChangeKind`（`SessionDirectory` / `RuntimeDirectory`）：`cd` 标记为 `SessionDirectory`，Worktree 进入/退出/恢复标记为 `RuntimeDirectory`，避免只关心真实会话目录变化的功能被 Worktree 临时目录误导；`workspace-management` 只对 `SessionDirectory` 换绑会话 Workspace，`RuntimeDirectory` 不登记临时目录、不改变归属。
- `CwdEventSink` / `SessionWorktreeHost` 增加同步事件出口（默认空操作，测试替身不实现也可），生产适配层用 `ctx.parallel` 分发并只记日志隔离订阅方失败；`cd`/Worktree 返回前等待完成。
- `session-controller` 的 `session.cd` 响应先按会话投影生成 JSON，再派发 `post/session/get` waterfall，使 `gitBranch`（及 `firstPrompt`/`customTitle` 等领域字段）与 `GET /session` 一致；会话 JSON 投影补上 `parentType` 保持既有字段覆盖。

## Capabilities

### New Capabilities

- `session-gitbranch-refresh`: 会话 `cd` 与 Worktree 进入/退出/恢复在返回前同步刷新 `gitBranch` 元数据，`session.cd` 响应与随后查询返回同一分支事实。

### Modified Capabilities

（无契约字段变化；`session.cd` 响应仍符合 `SessionCdResponse`，`git/CWD` 迁移与 Worktree 行为保持不变。）

## Impact

- 代码：
  - `crates/core/contracts/context-management-contracts/src/service/session-meta-cwd/events.rs`（新增同步事件）与 `tests/event_names.rs`
  - `crates/core/plugins/context-management/session-management/src/codeagent/session_meta_gitbranch/`、`src/codeagent/session_meta_cwd/`、`src/codeagent/session_worktree/`、对应 plugin 适配层
  - `crates/core/plugins/session-controller/src/api/cd.rs`、`src/api/session.rs`、`src/plugin.rs`
- 测试：新增 `tests/plugin/session_meta_gitbranch.rs` 与真实 Core 黑盒 `apps/server/tests/session_cd_gitbranch.rs`；`codeagent_session_meta_cwd.rs` 增加同步订阅等待/失败隔离用例。
- 兼容性：原有异步 `cwd_change` 行为保留；同步事件订阅方失败只记日志、不影响 `cd`/Worktree 结果；重复刷新按值幂等跳过。不新增环境变量、不改变外部 HTTP 契约，不改 bootstrap。
