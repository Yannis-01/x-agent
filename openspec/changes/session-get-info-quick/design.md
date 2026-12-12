# session.get 的返回前 waterfall

## Context

状态：`session.get` 的响应由 `session-management` 的 `session_http::get` 组装，经 `session_view::session_json` 投影成交付给客户端的 JSON。这个端点没有返回前的扩展点，其他领域无法在不修改会话插件的前提下补齐自己负责的字段。

已有的同类挂载点是 `crates/core/plugins/context-management/session-management/src/plugin/codeagent/context_http.rs` 的 `post/context/query`：端点在响应返回前派发 waterfall，compact-auto 之类的订阅方就地补齐字段，没有订阅方时原样返回。

### 横切约定

策略: 自主设计
参考源: `context_http.rs::dispatch_query_waterfall` 的 waterfall 派发与 fail-open 写法；`core-wire` 的 `SessionGetResponse200 = Session`。

- 业务代码只改 `crates/core/contracts/context-management-contracts` 与 `crates/core/plugins/context-management/session-management`；不动 wire DTO 与 `core-openapi`。
- 插件只使用 `cordis-plugin-sdk`；waterfall 经 `PluginRunContext` 根上下文派发。
- 日志只记事件名与错误分类，不记会话内容。
- 测试放在 crate 的 `tests/`：插件 HTTP 用例挂进 `tests/plugin/http.rs`、`tests/plugin.rs`。
- 生产代码不新增 `unwrap` / `expect`；数值字面量带类型后缀。

## Goals / Non-Goals

目标：提供一个与 `/context` 同构的 `session.get` 返回前 waterfall，让其他领域补齐字段；没有订阅方或分发失败时行为与新增之前一致。

边界：不改变 `session.get` 已有的字段投影；不为 `session.list` 单独派发 waterfall；不新增订阅方实现（权限插件等的订阅是后续任务）；不改 `session.update` 的行为。

## Decisions

### 文件结构

路径缩写仅用于本表：C=`crates/core/contracts/context-management-contracts`，S=`crates/core/plugins/context-management/session-management`。标「新」的文件为新增。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| C/src/service/session-get/mod.rs（新） | `SessionInfoGetEvent` waterfall 契约（事件名 `post/session/get`） | D1 | 1.2 |
| C/src/session/service/mod.rs | 导出 `SessionInfoGetEvent` | D1 | 1.2 |
| C/tests/event_names.rs | 断言事件名 | D1 | 1.1 |
| S/src/plugin/codeagent/session_http.rs | `session.get` 返回前派发 `SessionInfoGetEvent` | D1 | 1.2 |
| S/tests/plugin/http.rs | `session.get` 的 waterfall 与无订阅方用例 | D1 | 1.1 |
| B/tests/session_permission_mode_http.rs（新） | 真实回环 HTTP 的权限模式黑盒：创建时指定、切换后查询、重启后查询 | D2 | 1.4 |

### D1. 返回前 waterfall

新增 `SessionInfoGetEvent`：`Event::NAME = "post/session/get"`，`Args = Output = serde_json::Value`。名称与 `post/context/query` 同一形式——`post` 加端点操作名，表示「session.get 返回之前」这个挂载点；载荷就是响应 JSON 本身，订阅方不需要为会话详情再定义一份强类型 DTO。

`session_http::get` 在 `session_json` 之后派发：

1. 克隆一份终端载荷。
2. `root.waterfall::<SessionInfoGetEvent, _, _>(body, |body| async move { Ok(body) })`。
3. 成功时返回订阅方链条的最终载荷；失败时记一条 warn（`session_info_get_waterfall_failed`）并返回终端载荷。

这与 `context_http::dispatch_query_waterfall` 的 fail-open 口径一致：扩展点出错不能让一次只读查询失败。没有订阅方时 Cordis 直接返回原载荷，行为与新增之前完全一致。

`register` 已经持有根上下文（删除端点用它解析 `session-archive`），这里复用它，把 `root` 克隆进 `get` 的闭包；`get` 仍然接收上游新增的 `GetQuery`（`parentSessionId` 子代理会话定位），只增加一个根上下文参数。

### D2. 权限模式的端到端验证

权限模式由权限插件写进会话元数据，会话投影把它镜像到 `core-wire` 的顶层 `permission_mode` 字段（上游已交付）。本 change 用真实回环 HTTP 补三条黑盒验证，锁住「字段位置」与「三个生命周期时刻」：

1. **创建时指定**：`POST /api/v1/session` 带 `permission_mode`，创建响应与随后的 `GET` 都返回同一个模式，且顶层 `permission_mode` 与 `metadata.permission_mode` 一致。
2. **切换后查询**：`PATCH /api/v2/session/{id}` 切到另一个模式，`GET` 返回切换后的模式。
3. **重启后查询**：第一次进程用非默认模式建立会话后停止，第二次进程从转录重放元数据，`GET` 仍返回同一个模式。

黑盒用例放在 `crates/core/bootstrap/tests/`，与既有 `plugin_endpoints` / `session_update_http` / `session_archive_http` 同一形态：`LocalService` 起真实服务、回环 `TcpStream` 发请求、`tempfile` 提供数据目录。

## Test Design

期望值在写测试前锁定为字面量。

| 编号 | 场景 | 输入 | 期望 |
|---|---|---|---|
| T1 | 事件名 | — | `SessionInfoGetEvent::NAME == "post/session/get"` |
| T2 | waterfall 补齐字段 | 订阅方在响应体里写 `waterfallProbe = true` | `GET /api/v1/session/{id}` 返回 200 且顶层 `waterfallProbe == true`，原有字段（`id`、`title`）不受影响 |
| T3 | 没有订阅方 | 不订阅 | 200，顶层字段保持投影结果 |
| T4 | 查询失败不派发 | 会话不存在 | 404，错误信封不变 |
| T5 | 创建时指定权限模式 | `POST {"sessionId", "permission_mode": "plan"}` → `GET` | 创建响应与 `GET` 的顶层 `permission_mode` 都是 `"plan"`，`metadata.permission_mode` 也是 `"plan"` |
| T6 | 创建后切换权限模式 | 默认创建 → `PATCH {"permission_mode": "acceptEdits"}` → `GET` | 切换响应与 `GET` 的顶层 `permission_mode` 都是 `"acceptEdits"` |
| T7 | 重启后查询 | 用 `"plan"` 创建 → 停止服务 → 同目录重启 → `GET` | 200，顶层 `permission_mode` 为 `"plan"`，`metadata.permission_mode` 为 `"plan"` |
