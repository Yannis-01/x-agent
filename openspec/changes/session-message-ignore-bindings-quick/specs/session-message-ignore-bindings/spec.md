## ADDED Requirements

### Requirement: `session.messages` 接受并忽略 directory 与 workspace

`GET /session/{sessionID}/message` SHALL 接受契约 `SessionMessagesQuery` 中的 `directory` 与
`workspace` 查询参数，但 SHALL NOT 用它们做会话归属校验或定位：不匹配、相对路径、空白值以及
同时给出二者 SHALL NOT 返回 400，也不改变响应。消息读取 SHALL 仅由路径中的会话 ID 与其他查询参数
决定；`limit`、`before`/`after`/`around`、`role`、`skipGlobalScan`、`expandSubagent` 与
`parentSessionId` 的既有校验和语义 SHALL 保持不变。

#### Scenario: 不匹配的 directory 被忽略
- **WHEN** 请求 `GET /session/{id}/message?directory=<非会话目录>` 或 `?directory=relative/path`
- **THEN** 返回 `200` 与正常消息列表，与不带 `directory` 的响应一致

#### Scenario: workspace 与互斥组合被忽略
- **WHEN** 请求带任意 `workspace`、空白 `workspace`，或同时带 `directory` 与 `workspace`
- **THEN** 返回 `200` 与正常消息列表，不返回 `400`

#### Scenario: 其他参数校验保持不变
- **WHEN** 请求带非法 `limit`、`role`、未知或互斥游标
- **THEN** 仍返回 `400`，错误码 `session.invalid_request`

### Requirement: `session.diff` 系列端点接受并忽略 directory 与 workspace

`GET /session/{sessionID}/diff` 与 `GET /session/{sessionID}/working-tree-diff` SHALL 接受但忽略
查询参数 `directory` 与 `workspace`，不得因二者不匹配、相对路径或同时出现返回 400。差异查询目标
SHALL 继续由会话自身绑定的工作区与工作目录决定；非法 `format` 与空 `messageID` 等既有校验保持
不变。

#### Scenario: diff 归属参数被忽略
- **WHEN** 请求 diff 或 working-tree-diff 带 `workspace=unknown`、`directory=relative` 或
  `workspace=x&directory=y`
- **THEN** 返回正常差异响应而非 `400`
