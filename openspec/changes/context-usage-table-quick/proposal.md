## Why

`context` 插件目前只从会话消息的 API usage 汇总上下文用量，没有记录每次模型请求结束时的逐
请求用量明细。需要在模型请求成功结束时把本次请求的会话、Agent、模型和 token 用量写入独立的
SQLite `usage` 表，供后续消费方查询；当前不暴露读取接口。

## What Changes

- `context` 插件订阅模型服务的请求成功结束事件 `post/model-request`
  （`ModelRequestFinishedEvent`），在事件回调中异步透传原始 hook 决策，不阻断或改写模型请求。
- 新增 `usage` SQLite 表，列固定为 `session_id`（可空）、`agent_id`（可空）、`provider`、
  `model`、`input_token`、`output_token`、`cache_read`、`cache_create`、`request_id`。
- `usage` 数据存放在独立 SQLite 文件 `{config_home}/usage.db`，存储实现参考
  `session_meta` 的 `SqliteMetaStore`：独立 `Arc<Mutex<Connection>>`、`open`/`open_in_memory`
  与建表，不修改主 `SqliteStore` 或新增其接口。
- 字段来源按现有事件契约：`provider` 取 `ModelRef.provider_id`（缺失写空串），`model` 取
  `ModelRef.model_id`，token 三路取 `reply.usage`，`cache_create` 写 0，`request_id` 取
  `reply.message_id`（缺失写空串）；`session_id`/`agent_id` 取 `call.metadata` 的可选值。
- 插件写入失败只记录固定诊断日志，不影响模型请求；不提供读取 API 或消费方。

## Capabilities

### New Capabilities

- `context-usage-table`：`context` 插件在模型请求成功结束时写入 `usage` SQLite 表的字段口径、
  存储位置与故障隔离。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

- 代码：`crates/core/plugins/context-management/session-management` 的
  `codeagent/context`（新增 usage 存储与配置）、`plugin/codeagent/context.rs` 与测试；
  `crates/core/bootstrap-runtime/src/service/runtime_plugins.rs` 把会话配置根传给 `context`
  插件。
- 新运行文件：`{config_home}/usage.db`，首次写入时按需创建目录、数据库和 `usage` 表。
- 不改模型服务事件契约、主 `SqliteStore`、HTTP 路由与对外 SSE。
