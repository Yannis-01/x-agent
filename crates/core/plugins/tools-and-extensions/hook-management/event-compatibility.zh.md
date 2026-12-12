# CodeAgent 声明式 Hook 与当前业务契约

                                         
状态以当前 CodeAgentCore 调用点和锁定的契约版本为准。表中的缺口是业务 crate 需要提供的入参、时序或输出消费能力。

| 声明式事件 | 接入状态 | 能力提供 crate | 当前业务挂点 | 已满足 | 缺失 |
| --- | --- | --- | --- | --- | --- |
| PreToolUse | **部分可用，待联调适配** | `codeagent-plugin-tool-runtime` | Tool Runtime `tool.input.rewrite` → `tool.execute.before` → 可选 `tool.execute.ask` | `updatedInput` 改写工具入参、`deny` 阻止工具执行，均已通过集成测试。工具运行时复用同一次 Hook 结果完成改写和权限判断。 | **停止后续模型调用未接入**。需接收 `continue:false`，并在当次工具调用收尾后停止发起下一次模型请求。 |
|  |  | `codeagent-plugin-permission-approval` | 同上（`tool.execute.ask` 链路） | `ask` 决策已通过真实 Bootstrap + Tool Runtime + permission-approval 集成测试，由工具运行时交给现有审批链。 | — |
|  |  | `codeagent-plugin-agent-runtime` | 同上（停止续轮） | — | 需接收 `continue:false`，当次工具调用收尾后停止发起下一次模型请求。 |
| PostToolUse | **部分可用，待联调适配** | `codeagent-plugin-tool-runtime` | Tool Runtime `tool.execute.result` | 工具成功后触发 Hook，文本效果已交给 HookHost。 | — |
|  |  | `codeagent-plugin-agent-runtime` | 同上（消费文本效果） | — | 需在下一轮模型输入组装前消费上下文和系统消息。 |
| PostToolUseFailure | **部分可用，待联调适配** | `codeagent-plugin-tool-runtime` | Tool Runtime `tool.execute.result` | 工具异常或返回错误产物后触发 Hook。 | — |
|  |  | `codeagent-plugin-agent-runtime` | 同上（消费额外上下文） | — | 需消费额外上下文。 |
| PermissionRequest | **已实现并通过生产链路验收** | `codeagent-plugin-tool-runtime` | `tool.execute.ask` 前置 waterfall | 以有效工具输入发起 Hook。deny 转为 `AskResolution::Rejected`，在执行前终止工具调用且不创建审批。ask、defer 及无决定交给既有审批，allow 不越过审批所有权。 | 原生载荷没有具体权限资源标识，requested_permission 使用 `tool_execution`，approval_reasons 传原生解释。 |
|  |  | `codeagent-plugin-permission-approval` | 同上 | ask/defer 经真实 Bootstrap 集成测试进入 permission-approval，产生待审批请求；用户允许后工具执行，拒绝后工具终止。 | — |
| PermissionDenied | **已实现可用** | `codeagent-plugin-tool-runtime` | Tool Runtime `tool.execute.result` | 工具拒绝时触发 Hook，传入最终拒绝原因和可得参数。 | — |
|  |  | 其他权限域（按需确认） | — | — | 其他权限域如需覆盖，需提供关联到会话及原操作的拒绝通知。 |
| SessionStart | **待联调适配** | `codeagent-plugin-session-management` | Session Management `session.created`、`session.state_restored` | 现有会话事件已用于准备 Hook 配置快照。 | 需要会话就绪前的等待点，携带启动来源并允许应用初始上下文。 |
|  |  | `codeagent-plugin-agent-runtime` | 同上（初始上下文消费） | — | 需在首次模型调用前等待 SessionStart 屏障完成，并消费返回的初始上下文。 |
| SessionEnd | **待联调适配** | `codeagent-plugin-session-management` | Session Management `session.closed` | 现有会话关闭事件已用于清理 Hook 配置快照。 | 需要销毁前的有限时通知，携带 cwd 和结束原因。 |
| Stop | **挂点已具备，待接入** | `codeagent-plugin-agent-runtime` | 已有 `agent-runtime/loop.continuation` | 新版 Agent Runtime 已提供 Loop 生命周期、阶段和续推 waterfall。 | `agent-runtime/loop.continuation` 现在在本轮出错或模型没有工具调用时调用。Stop hook 可以接在它上面：返回 `is_continue = true` 表示要求继续，`input` 是交给下一轮模型请求的文字。尚未接入：hook-management 还没有监听这个 waterfall。 |
| StopFailure | **缺少业务载荷** | `codeagent-plugin-agent-runtime` | 已有 `agent-runtime/loop.stage` 的终结通知 | — | 需提供 Stop 执行失败的停止原因、错误及其关联。 |
| UserPromptSubmit | **缺少业务载荷** | `codeagent-plugin-agent-runtime` | 已有 `agent-runtime/loop.phase` | 已有 Context Assembly 阶段 waterfall，可作为模型请求前的候选边界。 | 实际用户输入和 AdapterCall 装配请求保存在 Loop 内部。需要携带本轮原始输入的提交挂点，以及上下文和系统消息消费。 |
| SubagentStart | **待联调适配** | `codeagent-plugin-agent-runtime` | Agent Runtime 子代理调度 | — | 需要启动前挂点、子代理身份及上下文注入接口。 |
| SubagentStop | **待联调适配** | `codeagent-plugin-agent-runtime` | Agent Runtime 子代理调度 | — | 需要子代理结束挂点，携带父子会话关联与结果。 |
| TaskCreated | **待联调适配** | 任务业务 crate（待确认） | 任务所有者 | — | 待确认统一任务拥有者与创建提交后的通知载荷。 |
| TaskCompleted | **待联调适配** | 任务业务 crate（待确认） | 任务所有者 | — | 待确认任务完成通知，需任务 ID、会话和完成状态。 |
| TeammateIdle | **待联调适配** | 协作调度 crate（待确认） | 协作调度方 | — | 待确认队友进入空闲时的生产者及队伍、成员和会话关联。 |
| PreCompact | **待联调适配** | `codeagent-plugin-session-management` | Context Management 声明了 `compact.pre_compact` | — | 未找到对应生产调用。需在压缩输入冻结前派发并消费额外上下文。 |
| PostCompact | **待联调适配** | `codeagent-plugin-session-management` | Context Management 声明了 `compact.post_compact` | — | 未找到对应生产调用。需携带压缩结果，并明确额外上下文应用到哪次模型输入。 |
|  |  | `codeagent-plugin-agent-runtime` | 同上（模型输入消费） | — | 需明确额外上下文应用到哪次模型输入。 |
| Elicitation | **待联调适配** | MCP 客户端运行时 crate（待确认） | MCP 客户端交互 | — | 需要发起用户问询前的可等待挂点，消费 accept、decline 或 cancel 和响应内容。 |
| ElicitationResult | **待联调适配** | MCP 客户端运行时 crate（待确认） | MCP 客户端交互 | — | 需要结果提交后的通知，包括请求关联和最终响应。 |
| InstructionsLoaded | **待联调适配** | `codeagent-plugin-session-management` | 指令装载方 | — | 需要装载后、提示词组装前的逐来源事件和额外上下文消费接口。 |
|  |  | `codeagent-plugin-agent-runtime` | 同上（上下文消费） | — | 需在提示词组装前消费额外上下文。 |
| CwdChanged | **待联调适配** | `codeagent-plugin-session-management` | Context Management 会话元数据变更 | — | 通用元数据事件可作为入口。需要可信的新旧 cwd、关联会话和上下文消费位置。 |
|  |  | `codeagent-plugin-agent-runtime` | 同上（上下文消费） | — | 需在下一轮 ContextAssembly 消费额外上下文。 |
| FileChanged | **待联调适配** | 工作区文件监听 crate（待确认） | 文件监听方 | — | 配置监听事件只覆盖配置文件。需工作区内已订阅路径的变更通知和额外上下文消费位置。 |
|  |  | `codeagent-plugin-agent-runtime` | 同上（上下文消费） | — | 需消费额外上下文。 |
| ConfigChange | **已实现可用** | `codeagent-plugin-configuration-and-feature-flags` | Settings `config.change.review` 和 `config.changed` | 外部编辑在发布前按已接纳的 Hook 配置审核，拒绝时保留旧快照。发布后刷新快照，只有内部写入在此时触发 Hook。输入包含 `source`（user_settings / additional_settings / project_settings / local_settings / policy_settings）与 `file_path`，matcher 按 `source` 过滤。 | 3.x 契约未提供 `changed_keys`。 |
| Setup | **待联调适配** | Core Bootstrap 或实际拥有 Setup 操作的执行环境 crate（待确认） | 执行宿主的工作区初始化 | — | 需要启动前等待点及环境增量应用端口。 |
| WorktreeCreate | **待联调适配** | `codeagent-plugin-session-management` | Context Management Worktree 服务 | — | 需要创建事务前的可等待决策与失败语义。 |
| WorktreeRemove | **待联调适配** | `codeagent-plugin-session-management` | Context Management Worktree 服务 | — | 需要移除完成后的工作区路径、会话关联和结果通知。 |
| MessageDisplay | **待联调适配** | `codeagent-plugin-agent-runtime` | Agent Runtime / 展示层 | — | 需要展示前的可等待变换，明确展示替换与持久化消息的边界。 |
|  |  | 展示侧 crate（待确认） | 同上 | — | 同上。 |
| Notification | **待联调适配** | 按通知子系统确认业务 crate | 客户端通知生产方 | — | 现有通知按子系统发出。需要确定哪些通知参与声明式 Hook，以及对应的可信会话和消息载荷。 |

`PreToolUse` 改写使用 Tool Runtime 的 owned producer 注册，运行时将 `tool.input.rewrite` 派发到该生产者自己的事件命名空间。决定只在当前插件代次中保存，按调用身份、会话、请求和截止时间关联。保存项持有原生调用对象，避免地址在读取前被复用。权限阶段取出决定，结果通知、后续调用清扫与代次退役会清除残留。未启用该生产者时，权限阶段仍可独立执行 Hook 并应用决定。原生工具调用会按可信 cwd 补齐会话快照，覆盖会话通知与首次调用之间的竞态。`PermissionRequest` 的 deny 终裁与 ask/defer 审批延续已通过真实 Bootstrap 装配、Tool Runtime prepare/invoke 和 permission-approval 集成测试。当前 Loop 工具阶段仍返回占位结果，工具阶段的 `stop_loop` 与上下文输出尚待真实工具执行和排序消费接线。

## 当前验收结论

| 范围 | 当前结论 |
| --- | --- |
| 工具改写 | 已实现并通过真实 Tool Runtime 集成测试。 |
| 工具拒绝 | 已实现并通过真实 Tool Runtime 集成测试。 |
| 工具审批请求 | Hooks 已将 deny、ask、defer 接入原生审批契约，并通过真实 Bootstrap + Tool Runtime + permission-approval 集成测试验证 deny 终裁和用户审批所有权。 |
| 工具后置 Hook | 成功、异常和错误工具产物均已有结果事件适配，模型上下文消费仍待 Agent Runtime 接线。 |
| 会话与配置 | 会话创建、恢复、关闭和配置变更已用于快照管理。SessionStart/SessionEnd 的声明式输出仍缺少对应的时序消费点。 |
| Agent Loop | 已发现生命周期、阶段和续推 waterfall。正常 Stop 的挂点已具备（续推 waterfall 在模型没有工具调用时调用），hook-management 尚未接入。用户输入提交、真实工具执行和后置上下文消费尚未形成完整生产链路。 |

当前 phase 的 `PermissionRequest` 生产链路验收已完成。

## Hook 处理器依赖的执行能力

| 处理器 | 能力提供 crate | 已满足 | 缺失 |
| --- | --- | --- | --- |
| `prompt` | `codeagent-plugin-model-access` | 已有模型服务和 Hook 执行端口。 | Hooks 需适配 `HookCapabilities::prompt`，传递可信调用者、模型选择、截止时间与取消，并返回可解码的结构化结果。 |
| `agent` | `codeagent-plugin-agent-runtime`、`codeagent-plugin-model-access` | 已有模型服务和 Hook 执行端口。 | Agent Runtime 需提供受限子代理入口，执行只读工具限制并返回判定。Hooks 需适配 `HookCapabilities::readonly_agent`。 |
| `mcp_tool` | MCP 客户端运行时 crate 待确认 | 已有 Hook 执行端口。 | MCP 客户端需提供按服务器和工具名执行的入口，校验调用权限、传递截止时间与取消，并返回工具结果。Hooks 需适配 `HookCapabilities::mcp`。 |

`codeagent-plugin-hook-management` 已有这三个处理器的执行端口和测试替身，生产端口联调仍待完成。

## 各业务 crate 需提供的能力建议

以下按 crate 维度列出：每个 crate 需提供哪些能力（waterfall/emit 挂点 + trait 供 hook-management 回写运行时状态）、兼容哪些声明式 hook、3.x 实现方式、需补充的功能。

核心原则：

1. **业务 crate 提供 waterfall/emit 挂点**——hook-management 在挂点触发时将 CodeAgent 声明式 hook 入参转换好传入
2. **业务 crate 提供 trait 供 hook-management 回写运行时状态**——hook 执行后如果出参需要修改业务 crate 的运行时状态（如注入上下文、请求停止、写入环境变量、替换展示内容等），hook-management 通过调用业务 crate 提供的 trait 来注入，而不是通过 waterfall 返回值带回
3. **不提供标准事件面映射**——每个业务 crate 按自己的实际挂点触发

### `codeagent-plugin-agent-runtime`

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| `AgentRuntimeHookSink` trait | trait 供 hook-management 调用 | PreToolUse（`continue:false`）、PostToolUse / PostToolUseFailure / SessionStart / UserPromptSubmit / PreCompact / PostCompact / InstructionsLoaded / CwdChanged / FileChanged / SubagentStart（`additional_context` + `system_message`） | 3.x 中 hook 返回的 `additionalContext` / `systemMessage` / `continue:false` 由 hook 管线直接写入 agent-loop 的上下文队列和停止标记 | Agent Runtime 需提供 async trait，hook-management 在任意 hook 执行后如果出参含这些字段则 `.await` 调用：`rust #[async_trait] pub trait AgentRuntimeHookSink: Send + Sync { async fn inject_context(&self, session_id: &str, additional_contexts: Vec<String>, system_message: Option<String>); async fn request_stop(&self, session_id: &str, reason: String); }` `inject_context` 把 additional_contexts / system_message 写入下一轮 ContextAssembly 待消费队列；`request_stop` 登记 `StopReason::Requested`。**适用于所有事件**，不依赖工具调用返回值。async 方法确保 hook-management `.await` 等待注入完成后再继续。 |
| 使用 `agent-runtime/loop.continuation` | waterfall（已有） | Stop | `executeStopHooks` 返回 `decision: continue/block` | 不再新增 `StopDecisionWaterfall`。续推 waterfall 在模型没有工具调用时也会调用，Stop hook 的 `continue` 对应返回 `is_continue = true`，`block` 对应返回 `is_continue = false`；`continue` 附带的文字通过 `Continuation.input` 交给下一轮的模型请求。需要接入：在续推 waterfall 上注册监听器，执行 Stop hook 并转换它的决定。连续续推的计数与运行时不设上限的关系需要在接入时决定。续推 waterfall 同时承担出错后的重试，它的入参用 `error` 区分两种询问：接入时只在 `error` 为空的询问上执行 Stop hook，出错的轮次不执行。 |
| `LoopStageEvent` LoopEnd 补 `stop_reason` + `error` | 通知补字段 | StopFailure | Stop 执行失败后通知型 hook，携带 `stop_reason` + `error` | `LoopStage::LoopEnd` 通知存在，但不携带失败原因。需在 `LoopEnd` 变体中补充 `stop_reason` 和 `error` 字段。 |
| 新增 `UserPromptSubmitWaterfall` | waterfall | UserPromptSubmit | 用户输入提交时触发，hook 出参 `additionalContext` / `systemMessage` 通过 `AgentRuntimeHookSink` 注入 | 需在 `run_context_assembly` 前提供 waterfall，携带本轮原始用户输入（`prompt: string`）。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` / `systemMessage` 则调 `AgentRuntimeHookSink` 注入。Agent Runtime await 等待 waterfall 完成后再继续 ContextAssembly。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |
| 新增 `MessageDisplayWaterfall` | waterfall | MessageDisplay | 模型流式响应的每个 `text_delta` 到达时触发；消息结束时触发一次 `final=true`。hook 出参 `displayContent` 通过 `DisplayContentSink` trait 注入 | 需在流式响应 text_delta 处理中提供 waterfall，携带 `delta` / `turn_id` / `message_id` / `index` / `final`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `displayContent` 则调 `DisplayContentSink` trait 注入替换显示文本。await 等待 waterfall 完成后再渲染。**不需要消费 waterfall 返回值**——出参通过 trait 注入。**注意边界**：`displayContent` 只影响 TUI 渲染，不影响成绩单或模型上下文。不支持 matcher，对每个含文本的 delta 触发。默认超时 10 秒。 |
| 提供受限子代理入口 | trait 供 hook-management 调用 | agent 型 hook 处理器 | 3.x agent 型 hook 调用只读子代理执行多轮 query 循环 | Agent Runtime 需提供受限子代理入口 trait，执行只读工具限制并返回判定。Hooks 需适配 `HookCapabilities::readonly_agent`。 |

### `codeagent-plugin-tool-runtime`

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| `tool.input.rewrite` + `tool.execute.before` + `tool.execute.result` + `tool.execute.ask` 挂点 | waterfall/around（已实现） | PreToolUse、PostToolUse、PostToolUseFailure、PermissionRequest、PermissionDenied | 单段 waterfall | **两段式适配已实现**。无需新增挂点。`continue:false` / `additional_context` / `system_message` 通过 Agent Runtime 的 `AgentRuntimeHookSink` trait 注入，不经过 Tool Runtime 返回值。 |
| 真实 Tool Runtime + Bootstrap + permission-approval 链路联调测试 | 测试 | PermissionRequest | `executePermissionRequestHooks` 返回 `permissionDecision` | 已补真实 Bootstrap 集成测试：deny 在执行前终止，ask/defer 进入审批并等待用户回复。 |

### 子代理工具 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `SubagentStartWaterfall` | waterfall | SubagentStart | SubagentStart 在子代理启动前触发（注入上下文） | 子代理工具需提供启动前 waterfall，携带 `subagent_id` / `subagent_type` / `prompt`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` 则调 `AgentRuntimeHookSink` 注入子代理初始上下文。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |
| 新增 `SubagentStopWaterfall` | waterfall | SubagentStop | SubagentStop 在子代理结束后通知（Stop→SubagentStop 转换归子代理工具侧） | 子代理工具需提供结束 waterfall，携带 `subagent_id` / `stop_reason`。**注意**：Agent frontmatter 的 Stop 事件自动转换为 SubagentStop（Agent 的 Stop 指子代理结束），这个转换归子代理工具侧，hook-management 不感知子代理语义。**不需要消费 waterfall 返回值**。 |

### `codeagent-plugin-permission-approval`

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 真实审批链路联调测试 | 测试 | PreToolUse（ask 决策）、PermissionRequest | `ask` 决策由工具运行时交给现有审批链 | 已通过真实 Bootstrap 集成测试验证：待审批请求由本插件创建，允许后工具执行，拒绝后工具终止。 |

### `codeagent-plugin-session-management`

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `SessionReadyWaterfall` | waterfall | SessionStart | `executeSessionStartHooks` 在首次模型调用前执行，是**屏障型**——所有 hook 完成后才开始模型调用 | `SessionCreatedEvent` / `SessionStateRestoredEvent` observer 是通知型但无等待点。需新增 `SessionReadyWaterfall`，在会话创建后、首次模型调用前派发，携带 `source`（startup/resume/subagent）。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` / `systemMessage` 则调 `AgentRuntimeHookSink` 注入。Agent Runtime await 等待 waterfall 完成后再开始首次模型调用。**不需要消费 waterfall 返回值**——出参通过 trait 注入，waterfall 仅提供多 listener 串行 + await 等待能力。 |
| `SessionClosedEvent` 补 `cwd` + `reason` 字段 | 通知补字段 | SessionEnd | 会话结束触发通知型 hook，携带 `reason` | `SessionClosedEvent` 只携带 `session_id`。需补充 `cwd` 和 `reason` 字段。 |
| 新增 `CwdChangedWaterfall` | waterfall | CwdChanged | 工作目录变更后触发，hook 出参 `additionalContext` 通过 `AgentRuntimeHookSink` 注入 | 需在 `/cd` 切换 cwd 时提供 waterfall，携带 `previous_cwd` / `new_cwd` / `session_id`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` 则调 `AgentRuntimeHookSink` 注入。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |
| 新增 `WorktreeCreateWaterfall` | waterfall | WorktreeCreate | WorktreeCreate 在创建前触发（**例外：非零即中止**） | 需提供创建事务前可等待决策挂点，携带 `worktree_path` / `branch`，hook 返回 deny 或 exit 2 时中止创建（**例外语义：非零即中止**）。 |
| 新增 `WorktreeRemoveEvent` | 通知 | WorktreeRemove | WorktreeRemove 在移除后通知 | 需提供移除完成后通知，携带 `worktree_path` / `branch`。 |
| 实际调用 `compact.pre_compact` / `compact.post_compact` waterfall | waterfall | PreCompact、PostCompact | PreCompact 在压缩前触发；PostCompact 在压缩后触发 | Context Management 声明了这两个 waterfall 但未找到生产调用。PreCompact 需在压缩输入冻结前派发，携带 `current_tokens` / `threshold`；PostCompact 需在压缩完成后派发，携带 `previous_tokens` / `compacted_tokens`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` 则调 `AgentRuntimeHookSink` 注入。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |

### `codeagent-plugin-configuration-and-feature-flags`

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| `ConfigChanged` 补 `changed_keys` 字段 | 通知补字段 | ConfigChange | 外部编辑在发布前审核，内部写入在发布后通知 | 如需按键过滤，`ReviewSettingsChange` 与 `ConfigChanged` 共用的变更载荷需补充实际变更的配置键列表。 |

### `codeagent-plugin-model-access`

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 适配 `HookCapabilities::prompt` | trait 供 hook-management 调用 | prompt 型 hook 处理器 | 3.x prompt 型 hook 调用单轮模型推理 | 已有模型服务和 Hook 执行端口。Hooks 需适配 `HookCapabilities::prompt`，传递可信调用者、模型选择、截止时间与取消，并返回可解码的结构化结果。 |

### MCP 客户端运行时 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `ElicitationWaterfall` | waterfall | Elicitation | Elicitation 在 MCP 服务器请求用户输入前触发（可等待），hook 出参 `response` 通过 MCP 客户端 trait 注入 | 需提供发起用户问询前 waterfall，携带 `server` / `elicit_id` / `schema`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `response` 则注入。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |
| 新增 `ElicitationResultEvent` | 通知 | ElicitationResult | ElicitationResult 在结果提交后通知 | 需提供结果提交后通知，携带 `elicit_id` / `response` / `status`。 |
| 提供按服务器和工具名执行的入口 | trait 供 hook-management 调用 | mcp_tool 型 hook 处理器 | 3.x mcp_tool 型 hook 调用已连接 MCP 工具（零新建连接） | MCP 客户端需提供按服务器和工具名执行的入口 trait，校验调用权限、传递截止时间与取消，并返回工具结果。Hooks 需适配 `HookCapabilities::mcp`。 |

### 指令装载方（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `InstructionsLoadedWaterfall` | waterfall | InstructionsLoaded | 指令文件加载后触发，hook 出参 `additionalContext` 通过 `AgentRuntimeHookSink` 注入 | 需提供装载后、提示词组装前的 waterfall，携带 `instructions_path` / `instructions`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` 则调 `AgentRuntimeHookSink` 注入。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |

### 工作区文件监听 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `FileChangedWaterfall` | waterfall | FileChanged | 工作区内已订阅文件变更后触发，hook 出参 `additionalContext` 通过 `AgentRuntimeHookSink` 注入 | 需提供工作区内已订阅路径的变更 waterfall，携带 `file_path` / `change_type`（create/modify/delete）/ `session_id`。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` 则调 `AgentRuntimeHookSink` 注入。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |

### Setup 操作所属 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `SetupWaterfall` | waterfall | Setup | 显式 Setup 操作针对目标 workspace 触发，hook 出参 `additionalContext` 通过 `AgentRuntimeHookSink` 注入，`env_delta` 通过 `EnvironmentDeltaSink` 注入 | 需提供显式 Setup 操作的 waterfall，携带 `workspace` / `setup_type`（initial/resume）。不应因进程启动或单纯切换 cwd 自动重复触发。hook-management 注册 listener 执行 hook，hook 内部如果出参含 `additionalContext` 则调 `AgentRuntimeHookSink` 注入；如果出参含 `env_delta` 则调 `EnvironmentDeltaSink` 注入。**不需要消费 waterfall 返回值**——出参通过 trait 注入。 |
| `EnvironmentDeltaSink` trait | trait 供 hook-management 调用 | Setup（`env_delta`） | 3.x 中 hook 返回的 `env_delta` 写入 `CODEAGENT3_ENV_FILE` | 工作区初始化 crate 需提供 trait：`rust pub trait EnvironmentDeltaSink: Send + Sync { fn apply_env_delta(&self, session_id: &str, delta: HashMap<String, String>); }` hook-management 在 Setup hook 执行后如果出参含 `env_delta` 则调用此 trait 写入。 |

### 展示侧 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `MessageDisplayWaterfall` | waterfall | MessageDisplay | 消息展示前触发，返回 `displayContent` 替换展示内容 | 需提供展示前可等待变换挂点，携带 `message` / `display_type`，hook 返回 `displayContent`。 |
| `DisplayContentSink` trait | trait 供 hook-management 调用 | MessageDisplay（`displayContent`） | 3.x 中 hook 返回的 `displayContent` 替换展示内容 | 展示侧 crate 需提供 trait：`rust pub trait DisplayContentSink: Send + Sync { fn replace_display_content(&self, session_id: &str, content: String); }` hook-management 在 MessageDisplay hook 执行后如果出参含 `displayContent` 则调用此 trait 替换。 |

### 通知子系统（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `NotificationEvent` | 通知 | Notification | 内核向 hook 通知消息，通知型 | 需确认哪些通知参与声明式 Hook，并提供 `NotificationEvent`，携带 `message` / `level` / `session_id`。 |

### 任务业务 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `TaskCreatedEvent` | 通知 | TaskCreated | 任务创建时通知型 hook | 需提供任务创建通知，携带 `task_id` / `task_subject` / `task_description` / `session_id`。 |
| 新增 `TaskCompletedEvent` | 通知 | TaskCompleted | 任务完成时通知型 hook | 需提供任务完成通知，携带 `task_id` / `task_subject` / `result` / `session_id`。 |

### 协作调度 crate（待确认）

| 需提供的能力 | 能力类型 | 兼容的声明式 hook | 3.x 实现 | 需补充的功能 |
| --- | --- | --- | --- | --- |
| 新增 `TeammateIdleEvent` | 通知 | TeammateIdle | 队友空闲时通知型 hook | 需提供队友进入空闲时的通知，携带 `teammate_id` / `teammate_name` / `session_id`。 |

## 待实现与待联调的 crate 能力清单

| crate | waterfall/emit 挂点 | trait 供 hook-management 调用 |
| --- | --- | --- |
| `codeagent-plugin-agent-runtime` | ① 接入 `agent-runtime/loop.continuation`（已有 waterfall，需消费返回值 `is_continue` 和 `input`）   ② `UserPromptSubmitWaterfall`（不消费返回值）   ③ `MessageDisplayWaterfall`（不消费返回值）   ④ `LoopStageEvent` LoopEnd 补 `stop_reason` + `error` | ① `AgentRuntimeHookSink`（`inject_context` + `request_stop`，适用所有事件的 `additional_context` / `system_message` / `continue:false`）   ② `HookCapabilities::readonly_agent`（agent 型 hook 处理器） |
| 子代理工具 crate（待确认） | ① `SubagentStartWaterfall`（不消费返回值）   ② `SubagentStopWaterfall`（不消费返回值） | 无（`additional_context` 通过 `AgentRuntimeHookSink` 注入） |
| `codeagent-plugin-permission-approval` | 无 | 无（需补联调测试） |
| `codeagent-plugin-session-management` | ① `SessionReadyWaterfall`（不消费返回值）   ② `SessionClosedEvent` 补 `cwd` + `reason`   ③ `CwdChangedWaterfall`（不消费返回值）   ④ `WorktreeCreateWaterfall`（**需消费返回值** deny/exit 2 中止创建）+ `WorktreeRemoveEvent`   ⑤ `compact.pre_compact` / `compact.post_compact` 实际调用（不消费返回值） | 无（`additional_context` 通过 `AgentRuntimeHookSink` 注入） |
| `codeagent-plugin-configuration-and-feature-flags` | ① `ConfigChanged` 补 `changed_keys` | 无 |
| `codeagent-plugin-model-access` | 无 | ① `HookCapabilities::prompt`（prompt 型 hook 处理器） |
| MCP 客户端运行时 crate | ① `ElicitationWaterfall`（不消费返回值）   ② `ElicitationResultEvent` | ① `HookCapabilities::mcp`（mcp_tool 型 hook 处理器） |
| 指令装载方 | ① `InstructionsLoadedWaterfall`（不消费返回值） | 无 |
| 工作区文件监听 crate | ① `FileChangedWaterfall`（不消费返回值） | 无 |
| Setup 操作所属 crate | ① `SetupWaterfall`（不消费返回值） | ① `EnvironmentDeltaSink`（`apply_env_delta`，Setup 的 `env_delta`） |
| 展示侧 crate | ① `MessageDisplayWaterfall`（不消费返回值） | ① `DisplayContentSink`（`replace_display_content`） |
| 通知子系统 | ① `NotificationEvent` | 无 |
| 任务业务 crate | ① `TaskCreatedEvent`   ② `TaskCompletedEvent` | 无 |
| 协作调度 crate | ① `TeammateIdleEvent` | 无 |

## 适配模式说明

hook-management 的适配模式统一为两层：

### 层 1：waterfall/emit 挂点适配（入参转换）

1. **业务 crate 提供 waterfall/emit 挂点**（按上表）
2. **hook-management 在挂点触发时**：将业务 crate 的入参转换为 CodeAgent 声明式 hook 的入参格式（如 `tool_name` / `tool_input` / `session_id` / `cwd` 等）
3. **hook 执行完毕后**：hook 出参（`permissionDecision` / `updatedInput` / `additionalContext` / `systemMessage` / `decision` / `env_delta` / `displayContent` 等）由 hook-management 解析

### 层 2：trait 回写运行时状态（出参注入）

1. **业务 crate 提供 trait 供 hook-management 调用**（按上表）
2. **hook-management 在 hook 执行后**：如果出参需要修改业务 crate 的运行时状态，通过调用业务 crate 提供的 trait 来注入：
   - `additional_context` / `system_message` → 调 `AgentRuntimeHookSink::inject_context`
   - `continue:false` → 调 `AgentRuntimeHookSink::request_stop`
   - `env_delta` → 调 `EnvironmentDeltaSink::apply_env_delta`
   - `displayContent` → 调 `DisplayContentSink::replace_display_content`
   - `updatedInput` → 通过 waterfall 返回值带回（改写工具入参，属于 waterfall payload 而非运行时状态）
   - `permissionDecision` → 通过 waterfall 返回值带回（权限决策属于 waterfall payload）

**关键区分**：waterfall 返回值带回的是**本次调用链的决策性出参**（如改写入参、权限决策、停止决策）；trait 回写的是**运行时状态的持续性修改**（如注入下一轮上下文、写入环境变量、替换展示内容）。前者随 waterfall 消费，后者跨轮次生效。

**不再有标准事件面映射**——每个业务 crate 按自己的实际挂点触发，hook-management 负责在挂点和声明式 hook 之间做入参/出参转换。两段式触发（如 PreToolUse 的 `tool.input.rewrite` + `tool.execute.before`）由 hook-management 内部适配，业务 crate 只需提供各自独立的挂点。

## hook-management 兼容实现

以下兼容逻辑由 hook-management 内部实现，**不需要业务 crate 提供任何能力**。

### Stop 阻断计数（兼容 3.x 连续 8 次强制放行）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | `executeStopHooks` 返回 `decision: continue`（要求继续）时，hook 管线内部计数 +1；连续 8 次 continue 后第 9 次强制放行（返回 block）；有工具调用成功时计数清零 |
| hook-management 实现 | 接入 `agent-runtime/loop.continuation` 之后，hook-management 在它的处理逻辑中维护会话级阻断计数器（存 `sessions[sessionId]` 的 `stop_block_count: u32`）。每次 hook 返回 `continue` 时计数 +1；连续 8 次要求继续后，第 9 次强制放行（返回 `block`），不再调 waterfall；有工具调用成功时清零。计数逻辑已经实现，对续推 waterfall 的监听还没有注册。**Agent Runtime 已提供这个挂点，不需要改 `StopState`，不需要感知阻断计数逻辑。** |

续推 waterfall 在模型没有工具调用的每一轮都会询问，所以 Stop hook 要求继续时，这个计数会逐次累加。运行时不为续推设置次数上限；保留、调整还是去掉这个 8 次的上限，在接入 Stop hook 时决定。

### PreToolUse 两段式适配（兼容 3.x 改写 + 决策 + 停止）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | `executePreToolHooks` 单段并行执行，返回 `permissionDecision` + `updatedInput` + `additionalContexts` + `continue:false` |
| hook-management 实现 | hook-management 内部适配为两段：① 在 `tool.input.rewrite` 阶段执行 PreToolUse hook，改写入参 + 将决策存入 `PendingDecisions` Map；② 在 `tool.execute.before` 阶段取出决策返回 allow/deny。`continue:false` 通过调 `AgentRuntimeHookSink::request_stop` 注入。**Tool Runtime 只需提供 `tool.input.rewrite` + `tool.execute.before` 挂点，不需要感知两段式适配逻辑。** |

### `once` 语义（兼容 3.x 会话内只执行一次）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | frontmatter `once: true` 的 hook 执行成功后记入 `once_executed[sessionId]`，同会话后续触发跳过 |
| hook-management 实现 | hook-management 维护 `once_executed: HashMap<SessionId, HashSet<HookId>>`，hook 执行成功后标记，后续触发时跳过已标记的 hook。**业务 crate 不感知 `once` 语义。** |

### `async` / `asyncRewake`（兼容 3.x 后台投递与唤醒）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | `async: true` 后台投递不阻塞本轮决策；`asyncRewake: true` 带等待语义，exit 2 唤醒模型 |
| hook-management 实现 | hook-management 在 hook 执行前检查 `async` / `asyncRewake` 字段，决定是否等待结果。`async: true` 时不等待、结果丢弃或投递下一轮；`asyncRewake: true` 时等待 exit 2 唤醒。**业务 crate 只需提供 waterfall 挂点，不需要感知 async 语义。** |

### `if` 预过滤（兼容 3.x 条件过滤）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | `if` 字段在 PreToolUse / PostToolUse / PostToolUseFailure / PermissionRequest 四事件做预过滤，不命中则跳过该 hook |
| hook-management 实现 | hook-management 在 matcher 阶段执行 `if` 预过滤，不命中的 hook 不进入执行管线。**业务 crate 不感知 `if` 语义。** |

### matcher 四种写法（兼容 3.x 精确/管道/正则/通配符）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | matcher 支持精确 / 管道 / 正则 / 通配符四种写法 |
| hook-management 实现 | hook-management 内部 matcher 引擎处理四种写法，业务 crate 只提供按事件触发的 waterfall，不感知 matcher 逻辑。 |

### 方言归一（兼容 3.x 41 规范名 + 22 别名）

| 项 | 说明 |
| --- | --- |
| 3.x 行为 | 41 规范事件名 + 22 别名 = 63 合法配置键；别名归一化为规范键 |
| hook-management 实现 | hook-management 在配置装载阶段做别名归一，内部只存规范键。**业务 crate 只按自己的实际事件触发，不感知别名归一逻辑。** |
