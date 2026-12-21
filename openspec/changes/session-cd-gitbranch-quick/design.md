# `cd` / Worktree gitBranch 同步刷新设计

状态：定位结论与修复方案。

## 定位结论

实测当前 `master` 行为（真实 `LocalService` + HTTP + 两个 git 仓库）：

1. `cd` 前 `GET /session/{id}` 返回 `gitBranch: "branch-a"`。
2. `cd` 到 `branch-b` 仓库的响应 `session` 里**没有 `gitBranch` 字段**（`wire_session` 固定写 `None`，
   且 `cd` 端点没有派发 `post/session/get` waterfall）；响应内 `metadata.git_branch` 仍是旧值
   `branch-a`。
3. `cd` 成功后立即 `GET /session/{id}` 仍返回 `gitBranch: "branch-a"`；约 1 秒后才变为 `branch-b`。
   原因：`session/cwd_change` 经 `ctx.emit` 发布，异步监听器的尾部不等待，`session-meta-gitbranch`
   在响应组装之后才完成 `resolve_repo` 与元数据写入。
4. Worktree 恢复时 `session/state-restored` 分支监听按恢复载荷中的原始目录异步探测，同时 Worktree
   恢复监听切换目录并发出 `worktree_enter`；前者可能晚于后者写回原始分支，两类监听无排序保证。

## 决策

### D1 新增 `cwd_change_sync` 并行事件，业务方按需订阅

在本地 `context-management-contracts` 增加 `SessionCwdChangeSyncEvent`（事件名
`session-management/session/cwd_change_sync`，载荷复用 `SessionCwdChangePayload`）。原有异步
`SessionCwdChangeEvent` 保持 `emit` 语义不变；同步事件由发布方用 `ctx.parallel` 分发并等待所有
订阅方完成，失败只记日志、不影响目录切换结果。

- `CwdEventSink` 增加 `directory_changed_sync`（默认空操作）；生产 `CordisCwdEventSink` 用
  `ctx.parallel::<SessionCwdChangeSyncEvent>` 等待。`cd` 在异步事件后调用它。
- `SessionWorktreeHost` 增加 `emit_cwd_changed_sync`（默认空操作）；`emit_cwd_switch_if_changed`
  先发异步事件，再等待同步事件。Worktree 进入/退出/恢复复用同一目录切换链路。
- 需要返回前一致的业务方（当前是 `session-meta-gitbranch`）订阅 `cwd_change_sync`；慢副作用
  （`CwdChanged` hook、MCP 重连、workspace/扩展缓存）继续订阅异步事件。以后新增同步刷新事实
  只改业务插件订阅，不需要改 cwd/Worktree 或 bootstrap。

同步事件先用 `cwd_change` 让 `SessionFactsIndex` 等目录事实同步落表，再等待同步订阅方完成，
因此后续 `session/updated` 信封携带新目录，分支写入在响应前完成。

### D2 分支组件内按会话串行

`SessionMetaGitBranch` 增加 per-session 串行锁：`refresh`、`record`、`refresh_if_absent` 在同一会话内
依次执行并以当前元数据值判重，后开始的写入不会被先开始、后结束的异步探测覆盖；会话删除事件回收锁槽位。

`session/state-restored` 监听改用 `SessionService::get_cwd` 读取当前运行时目录（失败回退载荷目录）：
若 Worktree 恢复监听已先把运行时目录切到 Worktree，则探测 Worktree 分支；若尚未切换，恢复刷新在锁内
先完成，随后 Worktree 目录切换的同步事件再写入 Worktree 分支，最终结果稳定为 Worktree 分支。

### D2.5 `SessionCwdChangePayload.kind` 区分真实目录与运行时目录

`SessionCwdChangePayload` 增加 `kind: CwdChangeKind`：

- `SessionDirectory`：`cd` 切换真实会话工作目录（转录迁移、持久 `cwd`、事件作用域随之变化）；
- `RuntimeDirectory`：Worktree 进入/退出/恢复只切换运行时当前目录（真实会话目录、转录位置、作用域不变）。

异步与同步 `cwd_change` 事件共用该载荷。按语义只需要真实目录变化的消费方按 `kind` 过滤；
当前 `workspace-management` 的会话 Workspace 关联只在 `SessionDirectory` 时换绑，Worktree 临时目录
不登记新 Workspace。其余消费方（MCP 目录重连、hook 的 `CwdChanged`、目录事实标签、git 分支刷新）
保持既有行为，需要时可自行按 `kind` 判断。契约测试补 payload 构造字段，workspace-management 测试
补 `RuntimeDirectory` 不换绑、不登记 Workspace 的断言。

### D3 `session.cd` 响应走会话领域的同一投影链路

`session.cd` 处理器改为：

1. `session_json(&change.session)` 生成会话投影 JSON（补齐 `parentType`，与既有 `wire_session` 字段覆盖
   对齐）；
2. 在根上下文派发 `post/session/get` waterfall（`session-meta` 补 `firstPrompt`/`customTitle`/
   `gitBranch`，用量/选模/权限等订阅方照常补齐）；
3. 用 `{ session, previousDirectory, directory, trusted }` 组装响应。

直接返回 JSON 值而非反序列化回 `SessionCdResponse`，避免未来 waterfall 订阅方增加字段被
`deny_unknown_fields` 误拒；响应形状仍满足现有契约与测试。

### D4 不改动

- 不改 `session.cd` 请求体、HTTP 路径、错误映射与目录迁移/回滚逻辑。
- 不改 Worktree 创建/删除、hook、资产传播与逃逸守卫。
- 不把 `session/cwd_change` 的全量事件分发改为阻塞等待：`CwdChanged` hook、MCP 重连等订阅方
  仍保持非阻塞；需要返回前刷新的事实只订阅单独的 `cwd_change_sync` 事件。
- 不改会话伪造/测试替身的 `SessionWorktreeHost` 调用方：新增同步事件方法带默认空实现，Cordis
  适配层覆盖真实实现。

## 测试设计

- `crates/core/plugins/context-management/session-management/tests/plugin/session_meta_gitbranch.rs`：
  真实插件栈挂载 git、cwd、gitbranch、worktree；断言 `cd` 返回时元数据与返回会话 metadata 已是新
  分支、Worktree 进入/退出返回时元数据立即切换、等待异步事件后不回写旧分支。
- `crates/core/plugins/context-management/session-management/tests/plugin/codeagent_session_meta_cwd.rs`：
  同步订阅方在 `cd` 返回前完成、订阅方失败只记日志不影响 `cd`。
- `apps/server/tests/session_cd_gitbranch.rs`：真实 `LocalService` + TCP HTTP + JSONL 黑盒：
  - 两仓库 + 游离 HEAD 仓库：`cd` 响应 `session.gitBranch`、`metadata.git_branch` 与立即
    `GET /session` 一致，游离 HEAD 为 `null`，切回恢复；
  - 进入 Worktree 后立即查询为新分支，HTTP exit keep 后立即查询回原分支；再次进入后重启服务并
    `open_session`，等待恢复完成后分支稳定为 Worktree 分支，500ms 后不被回写为 `main`。

## 文件结构

| 仓库 | 文件 | 变更 |
| --- | --- | --- |
| Core | `crates/core/contracts/context-management-contracts/src/service/session-meta-cwd/events.rs` | 新增 `SessionCwdChangeSyncEvent` |
| Core | `crates/core/contracts/context-management-contracts/tests/event_names.rs` | 同步事件名称与信封断言 |
| Core | `.../session-management/src/codeagent/session_meta_gitbranch/session_meta_gitbranch.rs` | 按会话锁 + 串行刷新 |
| Core | `.../session-management/src/plugin/codeagent/session_meta_gitbranch.rs` | 订阅同步事件、恢复读当前目录、删除回收 |
| Core | `.../session-management/src/codeagent/session_meta_cwd/session_meta_cwd.rs`、`mod.rs` | 同步事件出口与 `cd` 等待 |
| Core | `.../session-management/src/plugin/codeagent/session_meta_cwd.rs` | `ctx.parallel` 分发同步事件 |
| Core | `.../session-management/src/codeagent/session_worktree/session_worktree.rs` | host 同步出口与目录切换等待 |
| Core | `.../session-management/src/plugin/codeagent/session_worktree.rs` | `ctx.parallel` 分发同步事件 |
| Core | `.../session-controller/src/api/cd.rs`、`session.rs`、`plugin.rs` | `cd` 响应 waterfall、`parentType` 投影 |
| Core | `apps/server/tests/session_cd_gitbranch.rs`、`.../tests/plugin/session_meta_gitbranch.rs` | 黑盒与插件回归 |
