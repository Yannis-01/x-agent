## Why

排查会话插件（`codeagent/context-management/session-management`）及相关适配层中使用会话
工作目录的代码时，确认上游主线已经补齐 `get_session_cwd` 与 `CwdChangeKind`（区分真实目录
切换与 worktree 运行时目录切换），`session-meta-cwd` 与 Workspace 关联据此正确区分真实目录。
仍有三处取值混用没有覆盖：

- 会话关闭事件的 `cwd` 在从注册表移除条目之后才读取 `get_workspace`，导致事件总是带
  `cwd: None`，而契约要求该字段是关闭时的当前工作目录；
- `fork_session` 沿用来源会话 init 的创建目录（`created_cwd`），来源会话 `cd` 后分叉的新
  会话仍落在旧目录，`created.cwd` 与工作区关联也随之错误；
- `hook-management` 的会话 cwd 缓存只在创建/恢复更新，`cd` 或 worktree 切换后压缩触发的
  SessionStart 仍用旧目录；
- 模型路由在目录型会话（无 workspace 标识）上的目录兜底取 `get_create_cwd`（创建目录），
  会话 `cd` 之后仍匹配旧项目的模型配置，而工作区关联已经跟随真实目录切换。

## What Changes

- 会话关闭：在移除注册表条目之前读取会话当前工作目录，写入 `SessionClosedPayload.cwd`。
- 模型路由：无 workspace 标识的会话按当前工作目录（`get_cwd`）匹配工作区；workspace 标识
  仍然优先。
- 分叉会话继承来源会话真实工作目录（`get_session_cwd`）：已登记取上下文，未登记按转录最后
  一条 `cwd` 元数据事实回退 init 目录；新 init、`created.cwd` 与内存分叉上下文同源。
- hook-management 订阅 `session/cwd_change` 同步刷新会话 cwd 缓存。
- 黑盒测试覆盖 `cd` 后分叉继承真实目录与关闭事件带出当前目录。

## Capabilities

### New Capabilities

- `session-cwd-usage`：会话工作目录三类取值的使用边界与上述剩余修正。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 代码：`crates/core/plugins/context-management/session-management` 的
  `codeagent/session/{session,fork}.rs`、`plugin/codeagent/session.rs`、对应测试；
  `crates/core/plugins/tools-and-extensions/hook-management/src/plugin/session.rs`；
  `crates/core/bootstrap/tests/integration/session_cwd_blackbox.rs`。
- 契约、HTTP 路由、wire DTO 不改。
- 行为变化：
  - 关闭事件带出关闭时的当前工作目录；
  - 目录型会话 `cd` 后模型路由按新当前目录匹配；
  - 来源会话 `cd` 后分叉的新会话继承真实目录，转录落点与数据目录一致；
  - 压缩触发的 SessionStart hook 使用最新会话目录。
