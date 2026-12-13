# Agent协同 · 子代理设计：实现状态与 TODO

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.12 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.12 实现状态与 TODO

> 本表是文档与实现之间的"欠账清单"，按**实际交付**分三档：✅ 已落地 / 🟡 已降级（路径在、能力缺，或只在
> 依赖缺席时降级）/ ⛔ 未落地。降级项只接端口、不做能力；替换 provider 或补映射即可启用。
> **Owner** 列是该项的负责方（"协同"指本插件 `agent_coordination` 的对应子模块）；TODO 行的"验收"写的是
> **目标形态**，不是当前行为。
> 门禁现状（2026-12-09）：catalog / SSOT / 边界 / 测试布局 / `cargo check --workspace --all-targets --locked`
> 全绿。边界门禁在临时 `[patch]` 指向仓外本地检出时仍通过（脚本只校验工作区成员的路径依赖）；
> 该 `[patch]` 仍是交付前必须删除的人工动作（见实现设计 §16）。

| 能力 | 当前状态 | Owner | 依赖/前置 | 接线点 | 验收（目标） |
|---|---|---|---|---|---|
| 子代理定义目录 | ✅ 已落地 | 协同/子代理 | `subagent-management`（`codeagent.subagent.catalog`） | `SubagentDefinition::resolve_definition`（§2.7） | 定义可查、`mode` 过滤、`Primary` 拒绝 |
| 同步子代理 | ✅ 已落地 | 协同/子代理 | session / agent_runtime / tool_runtime | `Subagent::dispatch` → `SyncExecution::execute` | `create_session`→`run_agent`→`wait_submission` 返回 `SyncResult` |
| 终止 / 续命 / 结果查询 / 批量等待 / 列表 | ✅ 已落地 | 协同/子代理 | 进程内派发台账（`DispatchGate`） | `terminate`/`resume_stopped`/`get_subagent_result`/`wait_subagents`/`list_subagents` | 终态、摘要、用量、输出位置可读；归属校验生效 |
| 恢复候选 + 批量恢复 | ✅ 已落地（进程内） | 协同/子代理 | 派发台账 | `query_recovery_candidates`/`batch_recover` | 只列 `Failed` 且 `error_type` 已知的记录；推荐/手动分类；单个失败不影响其余 |
| 2 条恢复 REST | ✅ 已落地 | 协同/HTTP | http-server（`HttpServerService`） | 插件 `src/http/recovery.rs`（代次守卫 + `core_wire::ErrorResponse`） | 候选裸数组、批量恢复逐个续跑；401/400/`unavailable` 按契约 |
| 派发门控（深度 5 / 会话并发 10） | ✅ 已落地 | 协同/子代理 | `GateSettings`（3 个兼容环境变量） | `DispatchGate::reserve`（`subagent/gating.rs`） | 超限返回 `NestedDepthExceeded`/`ConcurrencyExceeded`；先深度后并发 |
| 模型取值解析（四类 + effort） | ✅ 已落地（上游） | 协同定义层 + agent-runtime | 定义层 `resolve_model` 解析别名与显式接入；接入标识可选仍未落地 |
| 四个工具 + 有序清理 | ✅ 已落地 | 协同/工具 | tool_runtime | `tools/{agent_tool,team_tools,message_tool}.rs`；defer 内 `unregister` → `drain_registration` | 注册名恰为 `Agent/TeamCreate/TeamDelete/SendMessage`；清理不残留 |
| `interactive` 语义 | ✅ 已落地 | core-primitives / agent-runtime | agent-runtime | `LaunchContextService` → `status(session).interactive`（§5.7） | 取自进程启动方式；fork 判定可用 |
| 任务注册表接入（`TaskJobsService` + 适配器） | ✅ 已落地 | 协同/子代理 | `task-jobs` 插件；槽在契约仓 `task-jobs-contracts` | `plugin.rs` 的 `optional::<TaskJobsService>()` → `ports/task_jobs.rs::TaskJobsRuntime` | 槽缺席退回 `DisabledTaskRuntime`；在位时 `register/progress/finish/stop` 全映射；登记声明 `Termination::Unsupported` |
| 通用任务取消的如实拒绝 | ✅ 已落地 | 协同/子代理 + task-jobs | `task-jobs` 的 `Termination::Unsupported` | 任务登记为不可停止；`POST /api/v2/task/{id}/cancel` / `TaskStop` 返回 `UnsupportedType`（HTTP 409） | 协调任务不会被通用取消写成假终态；停止走协同自己的终止/删除路径（中断 Run + 任务收尾） |
| 后台子代理（异步执行 + 通知） | ✅ 已落地（服务缺席时仍降级同步） | 协同/子代理 | 任务运行时 + 后台监控台账 | `BackgroundExecution::execute` → 登记 → `run_agent` → `BackgroundLedger::track` | 立即返回 `BackgroundResult{task_id, output_path}`；`task.*` 由注册表发射 |
| 后台监控台账（"任务永远 Running"的修复） | ✅ 已落地 | 协同/子代理 | `AgentRuntimeService::wait_submission` | `subagent/background_ledger.rs`；defer 里 `cancel_all` → `drain`（join） | 终态按运行报告 `finish`；终止认领先到时不 `finish`；等不到终态按 `Failed` 结算并记 WARN |
| 收场投影唯一化 + 报告归属 | ✅ 已落地 | 协同/子代理 | 运行报告（`SubmissionOutcome`） | `subagent/outcome.rs::project_outcome` 是“报告 → 状态/摘要/失败分类”的唯一投影，后台收场与续命收场共用；`settle_background*` 增加 `submission` 参数并返回 `Stale` | 同一份报告不会因“谁在等它”而落地成两个终态；一次“开始前被取消”的运行记 `Terminated` 而不是 `Failed`；旧监控的迟到报告不结算新运行；读不出记录与记录不存在分开处理（前者不 `finish`） |
| 继承型 fork | ✅ 已落地（任务运行时缺席时在分叉前拒绝） | 协同/子代理 + session-management | `SessionApi::fork_session`（session-management 已实现真实分叉） | `ForkExecution::tracked`（`subagent/execute_fork.rs`） | 父链接校验、`agent_id = 子会话`、任务登记 + 台账；失败留孤儿会话（不回滚）；与静默 fork 共用同一条分叉骨架 |
| 继承树（`InheritanceTree` / `LoopContext`） | ✅ 已落地 | agent-runtime | `agent-runtime-contracts` 的 `AgentContext.inheritance_tree` | `v2/runtime/inheritance.rs`；每次 Run 现拼 | 建树正确、`is_current` 唯一、父缺失当根；**只是结构事实**，不做第二道闸 |
| 子代理权限询问路由 | ✅ 已落地 | agent-runtime + tool-runtime + permission-approval + bootstrap | `core-contracts` 的 `CallContext.inheritance_tree`（`InheritanceTree` 由 agent-runtime-contracts 原路径转出） | agent-runtime 准备调用时写入；工具运行时复制到 `ToolCallOrigin`；`permission_event_mappings` 按 `subagent_root_agent_id` 改路由 | 子代理的 `permission.asked` 进入根节点所属会话，父会话界面可渲染；根代理与未带入树时保持原会话 |
| `task.*` 事件 + SSE | ✅ 已落地 | task-jobs + bootstrap | 任务注册表发射 + bootstrap `EventMapping` | 注册表 `plugin/jobs/events.rs`；`startup.rs::task_event_mappings` | 4 类事件按 core-wire、SSE 可见 |
| 团队附件瀑布 Mapper（邮箱 / 存活状态） | ✅ 已落地（见 team 子模块） | 协同/团队 | `ContextAttachmentsService` | `team/attachments/{mailbox,heartbeat}.rs` | 邮箱排空、心跳状态注入；序列化器重复注册幂等 |
| 隔离工作副本（临时 worktree） | ⛔ **TODO（worktree-isolation）** | session-management（`session-worktree`） | `session-worktree` 仍是"未实现"桩 | `ForkExecution` 在派发显式请求隔离时建临时工作区，并经 `CreateSessionParams.cwd` 指向它 | **目标**：请求隔离的继承型可建可收尾；终态按有无未提交变更保留/清理，`workspace_path`/`workspace_branch` 返回真实值。**默认不隔离**，未请求隔离时这两个字段恒为 `None` |
| 子代理元数据落盘（`agent-<id>.meta.json`） | ✅ 已落地 | 协同/子代理 | `FileSystemService`（fs 插件）与会话服务（`SessionApi::get_session_data_dir`） | `MetadataStoreLayer`（`subagent/metadata_store.rs`）；三种执行实现在建出子会话之后、`run_agent` 之前调 `record_metadata`；结果层在首次写入台账终态时调 `record_terminal_metadata` | 父会话目录下建出 `subagents/`，写 `agent-<id>.meta.json`（`agentType`/`worktreePath`/`nestedAgentDepth`/`description`/`parentID`/`status`/`startTime`/`endTime` 八个可选字段，`camelCase`，父会话用 `parentID`）；派发时写身份与开始时间，收场时补终态与结束时间；写失败只记 WARN，不改写派发结果 |
| `session.children`（子代理子会话列表） | ✅ 已落地（v1/v2） | session-controller + 协同/子代理 | `SessionApi::list_children` / `get_session`、`SessionMetaApi::get_session_metas`、`SubagentMetadataStore::read_metadata` | `session-controller/src/api/session_children.rs`；消费独立服务槽 `SubagentMetadataService`（`codeagent.agent.subagent-metadata`） | 响应契约 `SessionArray`（`core-wire` 的 `Session`）：`id`/`slug`/`projectID`/`directory`/`title`/`version`/`time.created`/`time.updated` 等已有字段 + `parentID`（元数据）+ `firstPrompt`（会话元数据）+ `messageCount`（会话详情）；元数据只用于判定子代理与 `parentID`，`agentType`/`description`/`status`/`startTime`/`endTime` **不进入响应**；无元数据、元数据损坏或父会话不一致的下级会话跳过；元数据服务缺席时按 `unavailable` 拒绝 |
| `get_session_data_dir` 真实接口 | ✅ 已落地 | 协同/子代理 | 会话服务（`SessionApi::get_session_data_dir`，session-management 已实现） | `subagent/metadata_store.rs` 的 `MetadataStoreLayer` 直接持有 `Arc<SessionService>` | **已达成**：按父会话回答 `{data-dir}/projects/{sanitize(工作目录)}/{session_id}/`（含 `cd` 迁移后的位置、worktree 切换不影响）；临时端口 `SessionDataDirectory`、`MockSessionDataDirectory` 与插件配置里的 `session_data_root` 已删除 |
| 跨重启续命/恢复（派发台账持久化） | ✅ 已落地（进程中断场景；上游失败分类见下一行） | 协同/子代理 | 每 agent 一个 `agent-<id>.ledger.json`，落在父会话自己的会话目录 `{session_data_dir(父会话)}/subagents/`（与 `meta.json`、子代理转录同一目录），每会话保留 20 条终态 | `resume_stopped`/`batch_recover`/`get_subagent_result`/`wait_subagents`/`record` 带父会话读盘；终态写盘后删内存 | **已达成**：重启后 `Pending`/`Running` 投影为 `Terminated` + `process_crashed` 候选并可续命；只有从未登记、已被淘汰或转录不存在的标识才按 `SessionRecordMissing` 拒绝 |
| 失败分类 C8（`rate_limit` / `api_error` / `no_response_requested`） | ⛔ **TODO（failure-classification）** | 协同/子代理 + 上游运行时契约 | `LoopError` / `AgentError` 没有结构化类别；模型层把限流折叠成 `Transient` | `execute_*` / 后台结算写入失败分类 | **目标**：运行失败按 C8 写入三个稳定分类，候选过滤能识别；在此之前上游失败通常不进候选，进程中断不受影响。统一定义 `CancelledBeforeStart` / `NotProcessed(Closing)` 的归类 |
| per-run 预算 `loop_limits` | ⛔ **TODO（per-run `loop_limits`）** | agent-runtime 契约 + Runtime worker | `RunAgentRequest` 没有 `loop_limits` 字段 | 定义 `max_turns` 经 `RunAgentRequest.loop_limits` 透传到 Loop | **目标**：`max_turns` 被 Loop 强制执行，`max_turns = 0` 拒绝派发 |
| 继承型 fork 的缓存写控制 | ⛔ **TODO（fork-cache-write）** | 协同/子代理 + model-access | 系统提示与工具面先要与父会话一致（`RequestContext`）；`CallControls.skip_cache_write` 没有透传通道，`cache_control` 生产端尚未落地 | `subagent/run_options.rs::agent_options`（所有执行形态与续命共用的选项装配点） | **目标**：分叉复用父会话前缀（`enable_prompt_caching`），本次后缀不写缓存（`skip_cache_write`）；在此之前按路由默认值处理，只多付写缓存溢价，不影响正确性 |
| 继承型 fork 的父会话请求快照（前缀对齐） | ⛔ **TODO（fork-prefix）** | 协同/子代理 + context-management | `ContextContextApi::get_request_context` 已可用；缺子会话级的 `pre/context` 覆盖注册与注销 | 分叉后取父 `RequestContext`，为子会话挂 `SystemMessageEdit::Override(parent.system)` + `tools_override` | **目标**：子会话每轮的系统提示与工具定义与父会话逐字节一致，缓存前缀可复用；在此之前系统提示取自定义层（调用方显式覆盖优先），只是语义接近 |
| 静默 fork（`RunMode::SilentFork`） | ✅ 已落地 | 协同/子代理 + session-management（`fork_session`） | 静默只关持久化副作用；分叉与会话服务已在 | `decide_form` 判成 `SubagentForm::SilentFork`；`ForkExecution::silent`（`subagent/execute_fork.rs`，与继承型共用分叉骨架）异步受理；`BackgroundLedger::track_silent` 等终态写回内存记录；协调器跳过台账登记与结算 | **已达成**：继承父上下文、异步受理；不写 `meta.json`、不登记任务、不发 `task_notification`、不写派发台账文件；结果经 `wait_subagents`/`get_subagent_result` 按 `agent_id` 取得，终止走 `terminate`；内存记录按父会话保留最近 20 条且不出现在 `list_subagents`。**限制**：仍会 fork 子会话并写转录（`TODO(silent-inherit)`）；`SubagentResult.summary` 受 `RESULT_MAX_CHARS` 截断（`TODO(silent-result-summary)`）；隔离暂不处理（`TODO(worktree-isolation)`） |
| 异步子代理不得调用异步工具 | 🟡 调用边界已落地、工具可见性未落地 | background-jobs + tool-runtime + agent-runtime | 后台 job 插件需提供"按任务限制工具可用性" | 调用边界：`subagent/run_options.rs::agent_options` 对后台与继承型 fork 写 `ToolPolicy.allow_background = Some(false)`，`agent-runtime` 的 `v2/loop_runtime` 据此把模型调用与工具调用的 `CallContext.allow_background` 置为 `false`；同时把派发形态写进 `AgentOptions.agent_kind`，随 `AgentContext.agent_kind` 与 `agent.*` 生命周期事件透出，供事件消费方区分形态；工具面裁剪：`subagent/definition.rs::tools_for` | **目标**：异步子代理不得把调用转到后台（调用边界已达成），异步工具也不进入它的可见面；可见面裁剪待后台 job 插件提供"按任务限制工具可用性" |
| 通知去重/预算 | 🟡 去重已落地、预算未落地 | 去重：任务注册表；预算：context-management（附件注入） | 去重由登记簿"首个终态生效"保证；预算需附件注入按轮计数 | 结果层 + 事件投影 + `context/attachments` | **目标**：单终态单通知（已达成）；每轮 5 条 / 32,000 字符的预算在注入侧按轮生效，超出部分留到下一轮 |
| 上下文插件消费 `AgentOptions.system_prompt` | 上游接入项 | context-prompt | context-prompt | 派发层写入 `AgentOptions.system_prompt`（§2.7） | 定义提示在上下文中生效 |
| 子会话清理（父会话删除/关闭） | 待定 | 待定（会话生命周期） | 会话删除能力 | 子代理清理流程 | 删除子会话与通知记录；**展示/导出/列表归 TUI/SDK，不在本方案** |
