## Context

`context` 插件当前在 `crates/core/plugins/context-management/session-management/src/plugin/codeagent/context.rs`
中装配，配置类型为 `()`，没有自己的持久化存储。模型服务的请求成功结束事件
`ModelRequestFinishedEvent`（`post/model-request`）在 `cac-llm-contracts` 中定义为 waterfall，
入参 `ModelRequestFinishedArgs` 提供 `model: ModelRef`、`call: Option<AdapterCall>` 与
`reply: ModelReplyView`。`ModelUsage` 当前只有 `input_tokens`、`output_tokens`、
`cached_input_tokens` 与 `cost_micros`，没有缓存创建字段；请求本地 id 也没有进入该事件。

## Goals / Non-Goals

**Goals:**

- 订阅 `post/model-request`，把每次成功结束的模型请求用量写入独立的 SQLite `usage` 表。
- 按约定字段落表，缺失的可选项存 SQL `NULL`，非可选项缺失存空串。
- 写入失败不影响模型请求结果，不阻塞或改写下游 hook 决策。
- 存储实现保持小而独立，不改主 `SqliteStore` 接口。

**Non-Goals:**

- 不新增读取 API、HTTP 端点或事件消费方。
- 不修改模型服务事件契约，不修改 `ModelUsage`。
- 不记录失败请求（只订阅成功结束事件）。
- 不写入主 `SqliteStore`，不新增迁移或主库接口。

## Decisions

### 存储位置与结构

参考 `session_meta/config.rs` 与 `session_meta/store.rs`：`ContextPlugin` 增加配置
`ContextPluginConfig { config_home: PathBuf }`，`Default` 取 `session::config::config_home()`；
bootstrap 的 `mount_context` 传入会话根目录（与 `session_meta.db`、`file_history.db` 同目录）。
数据库文件为 `{config_home}/usage.db`，新建 `codeagent/context/usage_store.rs`：

- `SqliteUsageStore` 持有 `Arc<Mutex<Connection>>`，提供 `open(path)`、`open_in_memory()` 和
  `insert(UsageRow)`；
- `USAGE_SCHEMA` 使用 `CREATE TABLE IF NOT EXISTS usage (...)`；
- 表列严格为任务给定的九列，不加额外主键列：
  `session_id TEXT, agent_id TEXT, provider TEXT NOT NULL, model TEXT NOT NULL,
  input_token INTEGER NOT NULL, output_token INTEGER NOT NULL, cache_read INTEGER NOT NULL,
  cache_create INTEGER NOT NULL, request_id TEXT NOT NULL`。

存储按需打开：`ContextPlugin::apply` 只登记监听与延迟初始化状态，第一次收到模型请求结束
事件时才创建目录、数据库和表，避免测试挂载插件时在默认配置目录产生文件。

### 事件订阅与字段映射

在 `ContextPlugin::apply` 注册 `Listener::<ModelRequestFinishedEvent>::around` 全局监听。
监听器先从事件参数构造 `UsageRow`，再 `next.run(args).await` 原样返回下游决策；使用
`around` 但不改写 `ModelRequestFinishedOutput`。

| 列 | 来源 |
| --- | --- |
| `session_id` | `args.call.metadata.session_id`，过滤空串后为 `Option<String>` |
| `agent_id` | `args.call.metadata.agent_id`，过滤空串后为 `Option<String>` |
| `provider` | `args.model.provider_id.unwrap_or_default()` |
| `model` | `args.model.model_id` |
| `input_token` | `args.reply.usage.input_tokens` |
| `output_token` | `args.reply.usage.output_tokens` |
| `cache_read` | `args.reply.usage.cached_input_tokens` |
| `cache_create` | `0`（当前事件契约不提供缓存创建量） |
| `request_id` | `args.reply.message_id.unwrap_or_default()` |

u64 token 以 `i64::try_from(value).unwrap_or(i64::MAX)` 写入 SQLite 整数列。`provider` 与
`request_id` 缺失时写空串以满足非空约束。

### 失败隔离

存储懒打开或 INSERT 失败时只记一条固定文案的 `warn` 日志（不记录路径、用户数据或错误详情
的路径部分），并继续调用下游 `next.run`。懒打开失败不缓存半初始化连接，下次事件会再次尝试。

## Test Design

| 用例 | 验证点 |
| --- | --- |
| `usage_store_writes_all_columns`（单元测试） | `open_in_memory` 建表并写入一行，九列值完整 |
| `usage_store_keeps_optional_columns_null`（单元测试） | `session_id`/`agent_id` 为 `None` 时存 `NULL` |
| `context_records_usage_on_model_request_finish`（集成测试） | 真实 `ContextPlugin` 挂载，派发 `post/model-request` 后 `usage.db` 有对应行，下游输出原样返回 |
| `context_records_usage_without_optional_identity`（集成测试） | `call` 缺失、`provider_id`/`message_id` 缺失时分别写 `NULL`/空串，`cache_create=0` |

验证命令：`cargo test -p codeagent-plugin-session-management`、
`cargo check --workspace --all-targets --locked`、`cargo fmt --check`、
`cargo clippy -p codeagent-plugin-session-management --all-targets`、
`python -B scripts/check_test_layout.py`、`python -B scripts/check_plugin_boundaries.py`、
`openspec validate context-usage-table-quick --strict`。
