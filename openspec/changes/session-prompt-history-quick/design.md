## Context

`core-openapi` 已声明 `session.history` 契约（`GET /session/history`，`visibility: internal`，scope `sessions:read`），`core-wire` 已生成 `SessionHistoryQuery`（`directory` 必填，`sessionId`/`limit`/`workspace` 可选，`limit` 1..=500）与 `SessionHistoryResponse200`（`entries[].display`、`entries[].timestamp`）。实现侧完全没有对应代码：`session-controller` 只注册 `prompt_async`、`abort`、`status`；`context-management` 里的 `SessionHistory` 是可逆行为历史（reversible effects），与输入历史无关，不能复用。

设计依据为 `CodeAgentRust/design` 下的会话管理详细设计（`GET /history（session.history）` 与 v2 对内接口全量表）。现状约定：`session-controller` 是根层宿主编排插件，占据 `crates/core/plugins/session-controller` 一个 crate，不占业务域；插件入口统一 `src/plugin.rs`，较大的适配拆入 `src/plugin/`。

约束：契约类型只从 `core-wire` 取，本仓不得重复定义 wire 结构；`history.jsonl` 属于用户级数据，目录布局必须与既有 `<config_home>/...` 一致（bootstrap 用 `<data-dir>/.cac`，与 `transcript` 的 `projects/` 同根）。

## Goals / Non-Goals

**Goals:**

- 用一条最小链路补齐 `session.history`：JSONL 存储 + v2 查询端点 + 插件装配。
- query/响应/错误码与 `core-openapi`、`core-wire` 契约逐字一致，客户端拿到的 JSON 可被契约类型原样解码。
- 端点随插件代次注册与撤销；退役后不再可达。
- 存储能力 `record` 留出进程内写入入口，供后续接线。

**Non-Goals:**

- 不订阅提示词提交事件，不改 `prompt_async` / `abort` / `status` 的行为（写入由后续变更接线）。
- 不发布 Cordis Service 槽：`session-controller` 没有自己的契约 crate，Service 槽按约定声明在 CodeAgentContracts，本次不改外部契约仓。
- 不做历史清理、去重、跨项目迁移，也不改 `core-openapi` 契约与 OpenAPI 导出计数。
- 不引入 SQLite：输入历史按既有设计保持 JSONL。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| `crates/core/plugins/session-controller/src/prompt_history/mod.rs` | 模块导读与导出 | AGENTS.md 职责拆分 |
| `crates/core/plugins/session-controller/src/prompt_history/store.rs` | `HistoryEntry`、`PromptHistory`：尾部有界读取、追加写入、目录过滤与排序 | specs/session-prompt-history/spec.md |
| `crates/core/plugins/session-controller/src/api/history.rs` | `GET /api/v2/session/history` 的提取、校验、错误映射 | 同上 |
| `crates/core/plugins/session-controller/src/plugin/prompt_history.rs` | `PromptHistoryPlugin` 的 Cordis 适配入口与配置 | 同上 |
| `crates/core/plugins/session-controller/src/{lib.rs,plugin.rs,api/mod.rs}` | 挂载点、导出与路由常量 | 同上 |
| `crates/core/bootstrap/src/service/runtime_plugins.rs` | 在会话路由之后挂载插件，配置根取 `<data-dir>/.cac` | 同上 |
| `crates/core/plugins/session-controller/tests/{prompt_history.rs,unit/prompt_history/store/tests.rs}` | 真实 HTTP 端点回归与存储单元用例 | AGENTS.md 测试布局 |

### 存储格式与读取策略

每行一个 JSON 对象：`{"display":..,"timestamp":..,"sessionId":..,"directory":..}`。解析使用 `serde` 且**不**启用 `deny_unknown_fields`，以便容忍 TUI 侧写入的额外字段（例如 `pastes`）；`sessionId`、`directory` 缺省可解析，缺 `directory` 的旧行因目录不匹配自然被过滤，缺 `display`/`timestamp` 的行解析失败被跳过。

读取只取文件尾部 `4 MiB`：从 `len - cap` 处定位，丢弃首个可能被截断的半行。历史文件只追加，因此尾部窗口足以覆盖最近的条目；这样避免为一次 Ctrl+R 把长期累积的文件整体读入内存。读取与写入都走 `tokio::task::spawn_blocking`，不阻塞运行时；写入用 `tokio::sync::Mutex` 串行化，避免多任务并发追加产生半行。

排序键是「是否属于请求会话」降序 + `timestamp` 降序，用 `f64::total_cmp` 比较以避免 `NaN` 引发 panic 或非全序；排序稳定，因此同时间戳条目保持文件顺序。

目录匹配在两侧都去掉末尾 `/`、`\` 后按字面比较，不做大小写折叠：Windows 下大小写不敏感的路径已在写入侧规范化，读侧再做折叠会把 `C:\a` 与 `c:\a` 当成同一项目，反而掩盖调用方传错目录。

### 端点与错误映射

路由只注册 v2（契约的挂载版本为 V2 数组）：`/api/v2/session/history`。handler 先取 `RequestPrincipal`，缺失直接 401；`Query<SessionHistoryQuery>` 由 `agent_plugin_http` 提取，缺 `directory` 或类型不符由提取器按 `/api/v2/session/history` 派生 `session.invalid_request`；`directory` 空白与 `limit` 越界由 handler 返回同样的错误码；`sessionId` 只用于排序，不校验是否存在（欢迎页没有会话也要能查）。

I/O 失败统一映射为 500（`ApiError::internal`），不把路径或系统错误文本回给客户端。

### 装配

bootstrap 在 `mount_agent_runtime` 里把 `data_dir` 传给 `mount_session_controller`，后者在会话控制插件之后以固定 `PluginId("session-prompt-history")` 挂载本插件，并检查返回的 `FiberState` 为 `Active`（与 `transcript-jsonl`、`session-export` 一致），避免「装配成功但没有端点」的静默失败。插件只 `require::<HttpServerService>()`，不依赖会话服务与 Runtime：输入历史与运行中的实例无关，未启动 Runtime 的宿主也能查询。

不新增 Service 槽；`PromptHistoryPlugin::prepare` 产出的 `Arc<PromptHistory>` 是运行输入，`record` 作为该类型的公开方法留给后续接线方（与 `session-export` 的 TODO 处理方式一致）。

## Risks / Trade-offs

- [尾部 4 MiB 窗口会漏掉更早的历史] → 与 Ctrl+R 只服务近期输入一致；窗口大小是常量并有单元用例覆盖半行丢弃逻辑，后续要扩大只改一处。
- [并发写入依赖进程内 Mutex，跨进程不安全] → 与既有 JSONL 数据的写入方一致（单宿主写），跨进程并发不在本次范围。
- [不折叠目录大小写] → 请求目录与写入目录不一致时查不到历史；由写入方统一传入绝对路径，用例覆盖「末尾分隔符不影响匹配」。
- [端点未接写入链路] → 端点当前只能读到外部写入方（后续事件接线或 TUI 直写）产生的条目；`record` 已备好，接线是独立变更。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 按目录过滤 | 目录 A 两条、目录 B 一条；请求 A 得到 2 条，解码为 `SessionHistoryResponse200` | `prompt_history_lists_only_the_requested_project` |
| 会话优先与倒序 | A/B 会话各两条，时间戳交叉；期望当前会话两条在前，组内时间戳大的在前 | `prompt_history_prioritizes_the_current_session` |
| 缺省与上限 | 同目录 120 条；缺省返回 100 条，`limit=5` 返回 5 条 | `prompt_history_applies_default_and_explicit_limits` |
| 越界与缺参 | `limit=0`、`limit=501`、无 `directory`；均 400 | `prompt_history_rejects_invalid_query` |
| 未鉴别 | 不注入 `RequestPrincipal`；401 且不读文件 | `prompt_history_requests_without_a_principal_are_refused` |
| 退役 | dispose 插件后请求同路径；404 | `prompt_history_routes_vanish_after_retirement` |
| 写入校验 | 空白输入返回错误且文件不增长；正常输入追加一行并可读回 | `prompt_history_record_appends_one_line` |
| 损坏行与半行 | 非法 JSON、缺字段、被截断的首行；只丢这些行 | `prompt_history_store_tolerates_damaged_lines` |
| 排序健壮性 | 时间戳为 `NaN` 与相同值；不 panic，稳定顺序 | `prompt_history_store_sorts_nan_timestamps_last` |
| 目录归一化 | 写入 `D:\p\`、请求 `D:\p`；匹配成功 | `prompt_history_store_ignores_trailing_separators` |

## Validation

先写测试确认端点缺失的 RED（404），再实施到 GREEN。执行 `cargo fmt --check`、`cargo check -p codeagent-plugin-session-controller --all-targets`、`cargo test -p codeagent-plugin-session-controller`、`cargo clippy -p codeagent-plugin-session-controller --all-targets -- -D warnings`、`python -B scripts/check_test_layout.py`，最后 `cargo check --workspace --all-targets --locked` 与相关 workspace 测试。运行产物只落在忽略的 `target/`。
