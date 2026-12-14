## Why

`server.reload` 与 `instance.dispose` 只有 OpenAPI 契约和 SDK 客户端方法，Core Bootstrap 没有生产路由；`instance.dispose` 仅在 SDK 测试夹具里固定返回 `true`。旧 CodeAgent 的行为（按类型聚合重载结果、200/207/500/409、按目录处置实例并发布 `server.instance.disposed`）需要在 Rust 侧以解耦方式恢复：HTTP 层只负责校验、触发事件和收集结果，具体重载/清理由各业务 crate 订阅实现。

## What Changes

- 新增 Cordis 生命周期事件契约 `server.reload.requested` 与 `server.instance.dispose.requested` 及其参与者结果类型，放在 `core-runtime-services`。
- 在 Core Bootstrap 注册 `POST /api/v1|v2/server/reload` 与 `POST /api/v1|v2/instance/dispose`，实现鉴权、参数归一化、逐类型事件派发与结果收集、状态码映射、实例级重载互斥，以及 dispose 完成后的 `server.instance.disposed` SSE 发布。
- reload 聚合完成后，只要不是全部失败就向 SSE 全局流发布 `server.reloaded`（新增能力，旧 handler 不发布）；SSE 公开事件目录把 `server.reloaded` 与 `server.instance.disposed` 登记为进程级事件。
- `session-controller` 订阅 `server.instance.dispose.requested`，恢复旧版“中止目标会话活动 Run”的能力；不关闭会话、不销毁运行时实例。
- `ServerState` 持有生命周期事件上下文与实例级重载锁；启动时绑定运行时上下文。
- 删除 `apps/server/tests/integration/rust_sdk.rs` 中固定返回 `true` 的 dispose 夹具路由，SDK 测试改走生产路由。
- 不新增 reload 的业务订阅者；未接入的类型在重载结果中如实记为失败。

## Capabilities

### New Capabilities

- `server-lifecycle-events`: 生命周期事件的载荷、事件名与参与者返回值契约。
- `server-reload-forwarding`: `POST /server/reload` 的鉴权、参数归一化、逐类型派发、结果聚合与状态码。
- `instance-dispose-forwarding`: `POST /instance/dispose` 的鉴权、目标解析、事件派发、`server.instance.disposed` 发布与响应。

### Modified Capabilities

无。

## Impact

- `crates/core/contracts/core-runtime-services`：新增 `server_lifecycle` 模块。
- `crates/core/bootstrap`：新增 `server_lifecycle` HTTP 模块、路由注册、`ServerState` 字段与启动绑定、集成测试。
- `apps/server/tests/integration/rust_sdk.rs`：删除测试夹具路由。
- 现有 `core-openapi` / `core-wire` 契约不变；业务 crate 后续按事件契约订阅即可获得重载/处置能力。
