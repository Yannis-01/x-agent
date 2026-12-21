## Why

`POST /api/v2/session/{sessionID}/cd`（`session.cd`）的当前实现与系统设计不一致：

- 系统设计（`system_spec/内核/上下文/会话/系统设计-内核-上下文-会话-会话数据管理.md`）规定：`trust=true` 时把目标目录信任保存到全局配置并继续；仅在客户端显式 `trust=false` 且目标目录未受信任时返回 403；`trust` 缺省（`undefined`）不拦截，保持向后兼容。接口全量表同样记录 `session.cd` 触碰「信任状态 saveGlobalConfig」，403 错误码为 `workspace.not_trusted`。
- 0.1.0 把缺省的 `trust` 当成 `false`（未受信任目录 403），`trust=true` 只放行不登记信任，响应与事件里的 `trusted` 取旧信任存储判定为 `false`。3.2 基线录制为 `trust=true` 登记信任后返回 `trusted: true`。

## What Changes

- `SessionMetaCwdApi::set_cwd` 的 `trust` 入参由 `bool` 改为 `Option<bool>`，以区分「显式 false」「显式 true」「缺省」三种声明。
- `session.cd` 的信任语义按设计落实：`Some(true)` 经 `DirectoryTrust` 端口（生产实现转发 `WorkspaceService::set_trust`）把目标目录登记为受信任并把响应/事件的 `trusted` 置为 `true`；`Some(false)` 且目标未受信任返回 `NotTrusted`（HTTP 403，错误码对齐为 `workspace.not_trusted`）且不产生副作用；`None` 不拦截、不写信任，`trusted` 取信任存储真实判定。
- `DirectoryTrust` 增加信任登记方法，`WorkspaceService` 适配为 `set_trust(directory, true)`；状态栏只读判定不变。
- 适配契约注释、单元测试、插件接线测试与会话控制器端点测试。
- 新增 `crates/core/bootstrap/tests/integration/session_cd_trust_blackbox.rs` 真实 HTTP 黑盒回归（`LocalService` + 回环 HTTP + 隔离配置目录）。

## Capabilities

### New Capabilities

- `session-cd-trust-semantics`: `cd` 对 `trust` 三种声明的行为、信任登记与响应/事件 `trusted` 口径。

### Modified Capabilities

（无已发布的 openspec 规格；`session-trust-check-quick` 的旧口径由本变更按系统设计修正。）

## Impact

- 代码：`crates/core/contracts/context-management-contracts/src/session/session-meta-cwd/`、`crates/core/plugins/context-management/session-management/src/codeagent/{workspace_trust,session_meta_cwd}` 及测试、`crates/core/plugins/session-controller/src/api/{cd,mod}.rs` 及测试、`crates/core/bootstrap/tests/sdv_runtime_facade_consumer.rs` 的 `NoCwd` 替身签名。
- 行为变化：未受信任目录不带 `trust` 不再 403；`trust=true` 会写入全局信任配置并返回 `trusted: true`；403 错误码改为 `workspace.not_trusted`。
