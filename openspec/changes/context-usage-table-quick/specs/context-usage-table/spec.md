## Purpose

规定 `context` 插件把模型请求成功结束事件的用量写入独立 SQLite `usage` 表的字段口径、存储
位置、订阅方式与故障隔离。

## ADDED Requirements

### Requirement: Context subscribes to model request completion

`context` 插件 SHALL 在装配时订阅模型服务的 `post/model-request`
（`ModelRequestFinishedEvent`）全局 waterfall，并在监听器中原样返回下游决策。

#### Scenario: Downstream decision is preserved
- **WHEN** 模型服务发布一次 `post/model-request` 事件且下游监听器改写或拒绝决策
- **THEN** `context` 监听器返回下游结果，不改写、中止或重试模型请求

### Requirement: Usage table schema and storage

`context` 插件 SHALL 在 `{config_home}/usage.db` 的独立 SQLite 数据库中创建 `usage` 表，列为
`session_id`、`agent_id`、`provider`、`model`、`input_token`、`output_token`、`cache_read`、
`cache_create`、`request_id`；其中 `session_id` 与 `agent_id` 可空，其余列 MUST NOT 为空。

#### Scenario: First usage event creates storage
- **WHEN** 插件收到第一条 `post/model-request` 且 `{config_home}/usage.db` 不存在
- **THEN** 插件创建目录、数据库与 `usage` 表并写入该行

### Requirement: Usage row field mapping

`context` 插件 SHALL 对每次 `post/model-request` 写入一行：
`session_id` 取 `call.metadata.session_id`（空串按 `NULL`），`agent_id` 取
`call.metadata.agent_id`（空串按 `NULL`），`provider` 取 `model.provider_id`（缺失为空串），
`model` 取 `model.model_id`，`input_token` 取 `reply.usage.input_tokens`，`output_token` 取
`reply.usage.output_tokens`，`cache_read` 取 `reply.usage.cached_input_tokens`，`cache_create`
写 0，`request_id` 取 `reply.message_id`（缺失为空串）。

#### Scenario: Successful model request with identity
- **WHEN** 模型请求成功结束且事件携带会话、Agent、provider、model 与回复消息标识
- **THEN** `usage` 表新增一行，九列与事件字段一一对应且 `cache_create` 为 0

#### Scenario: Optional identity is absent
- **WHEN** 事件没有结构化调用元数据或缺少 provider/回复消息标识
- **THEN** `session_id`/`agent_id` 写 `NULL`，缺失的 provider/request_id 写空串，其余字段照常写入

### Requirement: Usage write failure is isolated

存储打开或写入失败 SHALL NOT 传播到模型服务或修改 `post/model-request` 的下游决策；插件
SHALL 只记录固定文案的诊断日志，不记录绝对路径或用量内容。

#### Scenario: Storage path is unavailable
- **WHEN** `{config_home}` 或 `usage.db` 无法打开或写入
- **THEN** `post/model-request` 仍按下游结果完成，模型请求不失败
