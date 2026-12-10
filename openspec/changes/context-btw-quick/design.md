## Context

`context-btw` 在插件边界表中归上下文域的「会话辅助」能力（`sr.session-btw.side-question`，插件归属 `context-btw`）。仓内已有：

- 契约桩：`context-management-contracts` 的 `ContextBtwApi`（同步 `run_side_question(session_id, question, request: &RequestContext) -> Result<BtwReply, BtwError>`）、`ContextBtwService`（`codeagent.context.btw`）；
- 业务桩：`session-management/src/codeagent/context_btw/`，恒返回 `BtwError::Api("side questions are not implemented")`；
- 适配桩：`session-management/src/plugin/codeagent/context_btw.rs`，`InjectSpec::none()`、不注册端点；
- 传输契约：`core-openapi` 的 `session.side_question`（`POST /session/{sessionID}/side-question`）、`core_wire` 的 `SessionSideQuestionBody{question}` / `SideQuestionResponse{result, response, sessionId, usage}`。

请求上下文的组装已经存在并可复用：`ContextService::get_session_context` → `ContextContextApi::get_request_context`，产出的 `RequestContext` 就是「系统提示段 + 有效消息 + 工具清单」——正是设计稿要求的缓存安全三段前缀；且 `codeagent::context::request::adapter_message` 已在投影时丢弃压缩边界消息与空消息（对应 `getMessagesAfterCompactBoundary`）。

### 横切约定

- 模型调用一律经 v2 运行时服务 `LlmRuntimeService`（`prepare_call` + `AdapterCall`），与 `compact_llm` 同一条路径；不使用 v1 目录的纯文本 `KernelModelRequest`——后者无法携带系统提示段与工具缓存标记，会直接失去前缀复用。
- 日志只记诊断：会话 ID、结果判别、用量字段，不记问题与回答正文。
- 注释与文档使用中文；无法在现有契约内表达的分歧就地写 `TODO(...)`，不新增未约定的契约字段。

## Goals / Non-Goals

**Goals**

- `ContextBtwApi::run_side_question` 真正执行一次单轮、无工具、不写主对话的旁路请求，返回回答文本与用量。
- 复用请求上下文的前缀（系统提示段、消息、工具定义按原样送入），缺失时说明可观测的回退口径。
- 进行中的末尾 assistant 消息被剥离；问题经双锚定指令包裹。
- `POST /api/v2/session/{sessionID}/side-question` 端点按契约返回 `SideQuestionResponse`。
- bootstrap 挂载与退役顺序补齐，插件在真实运行时里可见、可解析、可退役。

**Non-Goals**

- 不改 subagent 插件，不新增 `runForkedAgent` 契约（记 `TODO(subagent)`）。
- 不实现 `/also` 斜杠命令解析、`btwUseCount` 使用计数、`sideQuestionCache` 组件重挂载防重发与 `prepare_btw_call` 的用法提示文案（契约未暴露，记 TODO）。
- 不改 `ContextTokenMeterService` 的 `/context` 汇报口径；不改 v1 路由（契约里没有该路由）。
- 不做缓存命中率埋点；本次只保证前缀字节一致。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 |
|---|---|---|
| crates/core/contracts/context-management-contracts/src/context/context-btw/api.rs | `run_side_question` 改为返回 `BoxFuture`，与 `ContextRecapApi` 等异步业务口一致 | 见「同步签名不能承载模型调用」 |
| crates/core/plugins/context-management/session-management/src/codeagent/context_btw/mod.rs | 模块导读与重导出 | — |
| …/context_btw/context_btw.rs | `ContextBtw`：装配（取模型、取请求上下文）+ 单轮调用 + 结果判别 + 用量映射 | AR-BTW-01/04/05 |
| …/context_btw/prompt.rs | 双锚定指令常量、问题包裹、空问题判定与用法提示 | AR-BTW-03 |
| …/context_btw/request.rs | 进行中 assistant 剥离、`AdapterCall` 构造（deny-all、单轮、skip_cache_write）、回复文本提取 | AR-BTW-02/03/04 |
| …/src/plugin/codeagent/context_btw.rs | Cordis 适配：`ContextBtwPlugin`、可选依赖、发布 `ContextBtwService`、注册端点 | — |
| …/src/plugin/codeagent/context_btw_http.rs | `POST /api/v2/session/{session_id}/side-question` 处理层与状态码 | 契约 `session.side_question` |
| crates/core/bootstrap/src/service/runtime_plugins.rs | 在 context LLM 服务组内挂载、在退役列表最前撤下 | 依赖顺序 |
| …/tests/support/btw_model.rs、tests/support/mod.rs | 可配置回复/用量/失败的 v2 模型假件 | 测试 |
| …/tests/unit/codeagent/context_btw/{tests.rs,http.rs} | 业务规则与端点状态码测试 | 测试 |

以上 Rust 路径除 bootstrap 外均在 `crates/core/` 下；测试按仓内约定放 `tests/`，src 内不新增测试文件。

### 同步签名不能承载模型调用

`ContextBtwApi::run_side_question` 现为同步方法，而模型调用、请求上下文组装都是 `async`。同步签名只有三条路：阻塞桥接（`block_in_place`/`block_on`）、另起线程、或改签名。前两者在 `current_thread` 运行时（`#[tokio::test]` 默认）会 panic 或挂死，且设计稿明确要求旁路请求持有取消信号与时限——阻塞桥接会把取消信号挡在调用线程外。

因此把该方法改为返回 `BoxFuture<'a, Result<BtwReply, BtwError>>`，与同目录 `ContextRecapApi::generate_recap`、`SessionApi` 的异步口口径一致。契约 crate 在本仓内（`crates/core/contracts/context-management-contracts`），调用方只有本插件的桩与即将落地的实现，改动无外部影响。

### 前缀复用与回退

`run_side_question` 取调用方传入的 `RequestContext`，把 `system`（系统提示段）与 `messages`（有效消息）原样送入 `AdapterCall`：

- 命中路径：调用方用当前修订的 `get_request_context` 组装，字节与主循环一致，可命中前缀缓存（AR-BTW-01 的 `getLastCacheSafeParams` 等价物）。
- 回退路径：调用方未给出快照时按最新修订组装；两者都是同一条 `get_request_context`，不再直调 `context-prompt`（与设计稿「经 context 请求上下文重建」一致）。
- 句柄缺失（新会话）：上下文句柄由 agentloop 在会话启动时创建，因此「刚建好、还没跑过一轮」的会话查不到句柄。此时先 `open_session` 确认会话存在，再经 `create_session_context` 加载已持久化的会话（与 `/context` 端点 `ensure_context_open` 同一取舍）；未知会话仍按「会话不可用」返回 404，不代建上下文。这条路径与设计稿「快照缺失时从 transcript 重建」对应。

`TODO(subagent)`：设计稿的 stop-hooks 缓存安全参数快照（主线程逐轮保存的前缀字节）在本仓没有端口；只要主循环与旁路都用同一修订的 `get_request_context`，前缀字节就已一致，差异仅在于「主线程在 stop hook 时刻保存的快照」与「旁路当前重算」之间可能夹带新的轮次写入。subagent 插件落地后由它统一持有快照，本插件改为消费。

`TODO(ar-btw-05)`：`thinkingConfig` 必须继承主线程（它是 API cache key 的一部分），但 `RequestContext` 不携带思考配置，`CallControls` 无法从中还原；本插件不设 `thinking`，按「不覆盖」处理——若宿主默认与主线程不同，缓存键会失配。

### 旁路副作用边界

| 约束 | 落点 |
|---|---|
| 工具 deny-all（AR-BTW-04） | `AdapterCall.tools` 恒为空 `Vec::new()`；即便模型产出结构化工具块也按「违规调工具」处理，不执行 |
| 单轮（maxTurns=1） | `CallBudget{max_attempts: 1}`；只发一次 `prepare_call`，拿到终态即结束，不再续轮 |
| 不写主对话（skipTranscript） | 不调用 `SessionApi::append_message`，不发布消息事件 |
| 不共享此后缀（skipCacheWrite） | `CallControls.skip_cache_write = Some(true)`、`enable_prompt_caching = Some(true)` |
| 不继承会话上下文（clearSessionContext） | 旁路不复用 agentloop 的会话上下文，工具清单显式置空后发出 |

回复判别：

- 有文本块 → `Ok(BtwReply{response, usage})`；多条文本块顺序拼接（thinking 块展平防御：思考块不参与拼接，不影响后续文本块被读到）。
- 无文本但含工具调用块 → `Ok(BtwReply)` 且 response 为设计稿原文提示（`The model tried to call <name> instead of answering directly...`），本轮终止，提示用户改述。
- 无任何可用内容 → `Err(BtwError::NoResponse)`。
- 分发失败 / 超时 / 取消 → `Err(BtwError::Api(text))`，text 是 `(API error: <公开错误码或消息>)` 形状，不携带上游原文与提示词。

用量映射：`ModelUsage{input_tokens, output_tokens, cached_input_tokens}` → `NormalizedTokenUsage{input_tokens, output_tokens, cache_read_input_tokens}`；`cache_creation_input_tokens` 恒 0（`TODO(usage)`：`ModelUsage` 不区分缓存写入，契约有该字段但上游未回传）。

### 端点与状态码

| 状态 | 触发条件 | 响应体 |
|---|---|---|
| 200 | 任何业务终态 | `SideQuestionResponse`（`result` 判别 `ok` / `api-error` / `no-response`） |
| 400 | 会话 ID 不是 UUID 形状（与会话端点同口径） | `ApiError` 信封 |
| 404 | 会话未在上下文服务登记，或上下文服务缺席 | `ApiError` 信封（`not_found`） |
| 500 | 不可归因的内部失败 | `ApiError` 信封 |

只注册 v2：`core-openapi` 的 `src/v1` 下没有该路由，不补契约外的端点。`response` 字段是 `Option<Option<String>>`（契约的可空语义）：业务失败时按判别值省略，`ok` 时给文本。

`TODO(ar-btw-06)`：设计稿的 `sideQuestionCache` 用于防组件重挂载重发，只在下一次 `/also` 调用时清空。端点是无状态请求，本仓没有该缓存的归属插件；重复请求会重复调用模型，按 TODO 跟进。

`TODO(ar-btw-07)`：设计稿的 `prepare_btw_call`（参数校验、`btwUseCount` 递增、清缓存、空参数返回用法提示）不在契约内。本次把空问题判定放进业务层：去空白后为空直接 `NoResponse`，用法提示常量保留在 `prompt.rs` 供后续接命令层时复用。

### 装配与退役顺序

`context-btw` 依赖 `ContextService`（请求上下文）、`LlmRuntimeService`（模型）、可选 `HttpServerService`（端点），因此与 `context-recap` 同组挂载：在 `mount_context_llm_services` 内、模型与权限插件之后；退役列表放在该组最前（与会话服务和模型目录相反的顺序）。

依赖全部声明为**可选**：模型服务缺席时旁路返回 `NoResponse`（「运行时未就绪」的契约语义），HTTP 服务缺席时只发布服务不注册端点，插件照常激活。

启动活动时刻（设计稿 `touchSessionActivity`）：`TODO(session-activity)`——`SessionApi` 没有该端口，活动时刻由 `session/activity-started|stopped` 事件维护且旁路不改会话状态，本次不发布。

## Test Design

| 场景 | 输入及字面量期望 | 测试 |
|---|---|---|
| 单轮无工具成功 | 问题 "what?\n"；录制 `AdapterCall`：`tools` 为空、`purpose=Auxiliary`、`max_attempts=1`、`skip_cache_write=true`、末条 user 消息含双锚定指令与问题；返回文本与用量逐字段断言 | btw_ok_carries_text_and_usage |
| 前缀复用 | 请求上下文 system 两段（含 `cache_control=FiveMinutes`）、三条消息；录制调用的 `system` 段数与 `cache_control` 不变且消息按序一致 | btw_reuses_request_prefix |
| 进行中 assistant 剥离 | 消息末尾为仅思考块 / 空文本的 assistant；录制调用的消息条数少 1，末条是旁路 user 消息 | btw_strips_in_progress_assistant |
| 工具尝试 | 回复只含 `ToolUse{name:"Read"}`；`result=ok` 且文本含 `The model tried to call Read` | btw_tool_attempt_returns_guidance |
| 空回复 | 回复只含思考块；`Err(NoResponse)`，无 `BtwReply` | btw_no_text_is_no_response |
| 分发失败 | 失败类别 `Unavailable`；`Err(Api)` 且文本以 `(API error:` 开头，不含提示词 | btw_failure_maps_to_api_error |
| 空问题 | 问题 `"   "`；`Err(NoResponse)` 且未发起模型调用 | btw_empty_question_skips_model |
| 模型服务缺席 | 未挂载 `LlmRuntimeService`；`Err(NoResponse)`，不 panic | btw_absent_model_is_no_response |
| 端点成功 | `POST /api/v2/session/<uuid>/side-question` body `{"question":"q"}`；200 且 `result=ok`、`response` 为模型文本、`usage` 四字段与假件一致 | http_side_question_ok |
| 端点无响应 | 模型只回思考块；200 且 `result=no-response`，`response` 省略 | http_side_question_no_response |
| 端点非法会话 | 路径 `not-a-uuid`；400 | http_side_question_invalid_session |
| 端点会话未登记 | 合法 UUID 但上下文服务没有该会话；404 | http_side_question_unknown_session |
| 句柄缺失可恢复 | 合法 UUID、会话存在、上下文句柄未登记；恢复后作答，`result=ok` | post_restores_the_context_for_a_session_without_a_handle |
| 无会话服务可确认 | 上下文与服务都查不到、且没有会话服务；404，不代建、不调用模型 | post_returns_not_found_without_a_session_service_to_confirm |
| 真实服务回环 | 真实 `LocalService` + 回环 HTTP：401 / 400 / 404 / 200 业务终态，v1 无该路由 | sdv_side_question_reports_business_terminal_states_over_loopback |

## Validation

1. 先写测试并确认 RED（`run_side_question` 仍返回未实现、端点不存在）。
2. 实施后跑 `cargo fmt --check`、`cargo check --workspace --all-targets --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`（确认无新增）、`cargo test -p codeagent-plugin-session-management`、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`。
3. 黑盒确认：bootstrap 挂载后 `ContextBtwService::NAME` 可解析，端点路由存在且按契约返回。
4. 运行记录与临时产物只落忽略的 `target/`；本次不跑真实模型联调（无可用凭据），以录制型假件覆盖装配与请求形状。
