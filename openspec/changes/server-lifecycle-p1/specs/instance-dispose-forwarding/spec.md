## ADDED Requirements

### Requirement: Dispose requires write authorization
`POST /api/v1/instance/dispose` 与 `POST /api/v2/instance/dispose` SHALL 只接受具备写权限的请求。未携带可识别凭据的请求由全局访问中间件在到达 handler 前以 `401` 拒绝，响应体为 Core 标准错误体：`type = "https://codeagent/errors/permission_denied"`、`code = "permission_denied"`、`detail = "Bearer token required"`；handler 内的写权限检查作为纵深防御保留。

#### Scenario: Missing credentials
- **WHEN** 不带 `Authorization` 请求 `/api/v1/instance/dispose`
- **THEN** 响应状态为 `401`，`type` 为 `https://codeagent/errors/permission_denied`，`code` 为 `permission_denied`，且不派发任何事件

### Requirement: Dispose target resolution
系统 SHALL 将查询参数 `directory` 与 `workspace` 去除首尾空白，空白值视为缺省；`directory` 缺省时使用进程当前工作目录；随后派发一次 `server.instance.dispose.requested` 并等待全部响应者完成。

#### Scenario: Explicit directory is forwarded
- **WHEN** 请求 `/api/v2/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo`
- **THEN** 响应者收到 `directory = Some("D:/workspace/demo")`

#### Scenario: Missing directory falls back to the working directory
- **WHEN** 请求 `/api/v1/instance/dispose` 不带 `directory`
- **THEN** 响应者收到的 `directory` 等于进程当前工作目录

#### Scenario: Workspace is forwarded
- **WHEN** 请求 `/api/v1/instance/dispose?directory=D%3A%2Fworkspace%2Fdemo&workspace=ws-1`
- **THEN** 响应者收到 `workspace = Some("ws-1")`

### Requirement: Dispose response
无论是否有响应者或响应者是否出错，接口 SHALL 在事件派发与结果收集完成后返回 `200` 与 JSON `true`。

#### Scenario: Participant reports aborted sessions
- **WHEN** 响应者返回 `aborted_sessions = 1`
- **THEN** 响应状态为 `200`，响应体为 `true`

#### Scenario: No participant is registered
- **WHEN** 没有任何响应者处理 `server.instance.dispose.requested`
- **THEN** 响应状态仍为 `200`，响应体为 `true`

#### Scenario: Participant callback fails
- **WHEN** 响应者回调返回错误
- **THEN** 响应状态仍为 `200`，响应体为 `true`

#### Scenario: Lifecycle context is not bound
- **WHEN** `ServerState` 未绑定生命周期事件上下文时调用 dispose
- **THEN** 不派发事件，响应状态为 `200`，响应体为 `true`

### Requirement: Instance disposed event
结果收集完成后，系统 SHALL 向 SSE 事件总线追加无会话的事件 `server.instance.disposed`，载荷为 `{"directory": "<目标目录>", "workspace"?: "<工作区>", "reason": "instance.dispose"}`；`workspace` 仅在请求提供时出现。

#### Scenario: Instance stream receives the event
- **WHEN** 以 `directory = D:/workspace/demo` 调用 dispose，且客户端已订阅该目录的实例事件流
- **THEN** 客户端收到 `server.instance.disposed`，`properties.directory = "D:/workspace/demo"`，`properties.reason = "instance.dispose"`

#### Scenario: Workspace is included in the event
- **WHEN** 以 `directory = D:/workspace/demo`、`workspace = ws-1` 调用 dispose
- **THEN** 事件的 `properties.workspace = "ws-1"`

### Requirement: The disposed event is published to the global stream only
`server.instance.disposed` SHALL 作为进程级事件只进入全局事件流；按 workspace 绑定的实例事件流 SHALL NOT 收到该事件。

#### Scenario: Global stream receives the event
- **WHEN** 客户端订阅全局事件流，随后以 `directory = D:/workspace/demo` 调用 dispose
- **THEN** 全局流收到 `server.instance.disposed`，`properties.directory = "D:/workspace/demo"`

#### Scenario: Instance stream does not receive the event
- **WHEN** 客户端同时订阅 `D:/workspace/demo` 的实例流与全局流，随后只处置 `D:/workspace/demo`
- **THEN** 全局流收到该事件，实例流没有收到该事件

### Requirement: Session-side subscriber aborts active runs without closing sessions
`session-controller` SHALL 订阅 `server.instance.dispose.requested`，按 `workspace`（优先）或 `directory` 列出目标会话并对每个会话中止活动 Run；它 SHALL NOT 关闭或删除会话，也 SHALL NOT 销毁运行时实例。

#### Scenario: Idle sessions survive dispose
- **WHEN** 目标目录下只有一个空闲会话时调用 dispose
- **THEN** 接口返回 `true`，该会话仍可读取，没有被关闭或删除
