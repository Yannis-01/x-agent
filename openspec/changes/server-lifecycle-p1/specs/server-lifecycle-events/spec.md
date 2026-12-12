## ADDED Requirements

### Requirement: Reload request event
系统 SHALL 定义名为 `server.reload.requested` 的 Cordis 事件，载荷携带 `reload_id`、`scope`、`target`、`directory`、`workspace`；每次派发只针对一个 `target`，响应者返回 `Option<ReloadPartResult>`，`None` 表示不处理该 `target`。

#### Scenario: Subscriber receives one dispatch per requested type
- **WHEN** 调用方以 `types = ["mcp", "skills"]` 请求重载，且已注册的响应者对两种类型都返回结果
- **THEN** 响应者按 `skills`、`mcp` 的顺序各收到一次派发，两次派发的 `reload_id` 相同，`target` 分别为 `skills` 与 `mcp`

#### Scenario: Responder declines a type
- **WHEN** 响应者对 `target = extensions` 返回 `None`
- **THEN** 该次派发不产生结果行，聚合层将其视为该类型无参与者

### Requirement: Instance dispose request event
系统 SHALL 定义名为 `server.instance.dispose.requested` 的 Cordis 事件，载荷携带 `directory`、`workspace`、`session_id`；响应者返回 `Option<InstanceDisposePartResult>`，`None` 表示没有需要处置的内容。

#### Scenario: Subscriber receives the resolved target
- **WHEN** HTTP 层解析出目标目录 `D:/workspace/demo` 与工作区 `ws-1` 后派发事件
- **THEN** 响应者收到 `directory = Some("D:/workspace/demo")`、`workspace = Some("ws-1")`、`session_id = None`

#### Scenario: Subscriber result is collected
- **WHEN** 两个响应者分别返回 `aborted_sessions = 1` 与 `closed_sessions = 2`
- **THEN** 聚合结果为 `aborted_sessions = 1`、`closed_sessions = 2`

### Requirement: Event names are stable
事件类型名 SHALL 恰为 `server.reload.requested` 与 `server.instance.dispose.requested`，不随 HTTP 版本变化。

#### Scenario: v1 and v2 share the event names
- **WHEN** 分别通过 `/api/v1/server/reload` 与 `/api/v2/server/reload` 触发重载
- **THEN** 两次派发的事件类型名均为 `server.reload.requested`
