## Purpose

规定 `session.statusline` 端点的注册、错误映射与状态简报的数据来源。

## ADDED Requirements

### Requirement: The statusline endpoint is registered on v2

`session-statusline` SHALL 注册 `POST /api/v2/session/{session_id}/statusline`，路径、入参与响应 SHALL 与 `core-openapi` 的 `session.statusline` 定义一致；v1 SHALL 不提供该端点。

#### Scenario: Registered route
- **WHEN** HTTP 服务在场
- **THEN** 存在 `POST /api/v2/session/{session_id}/statusline` 路由，v1 没有对应路由

#### Scenario: HTTP service absent
- **WHEN** HTTP 服务不在场
- **THEN** 插件照常启动，不注册任何路由

### Requirement: Unknown and malformed sessions are rejected

会话不存在时端点 SHALL 返回 404；会话 ID 形状非法时 SHALL 返回 400。

#### Scenario: Unknown session
- **WHEN** 请求的会话不存在
- **THEN** 响应 404

#### Scenario: Malformed session id
- **WHEN** 路径里的会话 ID 不是 UUID 形状
- **THEN** 响应 400

### Requirement: The brief is assembled from other plugins

状态简报 SHALL 按以下来源取值：会话当前模型取自模型选择器，权限模式取自权限插件的查询服务，标题取自会话查询，上下文窗口取自计量服务；服务端取不到且没有来源的字段 SHALL 回退为请求体里的值，仍没有时保持缺省。

#### Scenario: Values provided by other plugins
- **WHEN** 会话标题为 `T`、权限查询服务返回 `plan`、请求体带 `vimMode = "NORMAL"`
- **THEN** 简报的 `session_name` 为 `Some("T")`、`permission_mode` 为 `Some("plan")`、`vim_mode` 为 `Some("NORMAL")`

#### Scenario: No source for a field
- **WHEN** 没有任何服务提供成本统计与额外工作目录，请求体也没有给出
- **THEN** 简报的 `cost` 与 `added_dirs` 为 `None`

### Requirement: No configured command reports failure

没有配置状态栏命令时端点 SHALL 返回 200，`succeeded` 为 `false`，并省略 `output` 与 `command`。

#### Scenario: Command is not configured
- **WHEN** 对存在的会话调用端点
- **THEN** 响应 200，正文为 `{"succeeded": false}`
