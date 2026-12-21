# 3.1.6 详细设计 — Agent协同插件 · 子代理（Subagent）子模块

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.1 节，另含文档元信息与实现状态。各章内容原样保留，章节编号沿用拆分前的设计文档。

> **变更类型**：架构重构——Agent协同插件子代理子模块 Rust 设计，使用 Rust 语言开发
> **创建日期**：2026-11-24
> **关联文档**：需求规格 system_spec/内核/执行与调度/Agent协同/系统设计-内核-执行与调度-Agent协同-子代理.md、总体设计（详细设计-内核-执行与调度-Agent协同插件-总体设计.md）、完整版（详细设计-内核-执行与调度-ToolExecutor工具插件.md）
> **约束**：重构后保证当前已提供的子代理相关功能保持不变，对外暴露面与需求规格一致
> **文档定位**：本文档是 Agent协同插件子代理子模块的详细设计，覆盖子代理的定义层/派发层/执行层/结果与生命周期层；插件总体架构、ToolExecutor 工具插件、共享层见总体设计文档。

---

> **2026-12-16 修订横幅**：`agent_coordination` 已拆分为 `subagent` + `agent_team` 两个 L2 插件
> （拆分设计见 [docs/superpowers/specs/2026-12-16-agent-coordination-split-design.md](../../../superpowers/specs/2026-12-16-agent-coordination-split-design.md)）。
> 本目录历史章节中的旧名（`agent-coordination` crate、`agent-coordination-contracts`、
> `codeagent.agent.coordination`、合并工具的表述）按存档保留：现状以新契约为准——子代理插件
> `codeagent-plugin-subagent` 只含派发链路（契约 `subagent-contracts`），`Agent` 工具不再接受
> 团队参数，`SendMessage` 变为子代理专用并恒注册；任务端口适配器移入公共 crate
> `crates/common/task-jobs-adapter` 与团队插件共享。

## 实现状态（2026-12-09）

> **已交付**：契约 crate 落在本仓 `crates/core/contracts/agent-coordination-contracts`（`subagent/{type,api}.rs`），
> 插件 crate 在 `crates/core/plugins/execution-and-scheduling/agent-coordination`。本轮（收口轮）把任务注册表（`task-jobs`）接成真实端口：
> 后台子代理与继承型 fork **不再降级**，终态由在途 activation 表等待并结算；7 条 REST（5 团队 + 2 恢复）
> 在插件内注册；模型支持**四类**取值（角色别名在协同层派发前解析）。团队侧 SSE 事件**声明 13 类、发射 5 类**（成员状态/档位/终止、收件箱消息、团队删除），其余 8 类待事实来源，见 [团队 SSE 事件与映射](../team/13-events-and-sse.md)。
> 另外，三种执行形态在**建出子会话之后、`run_agent` 之前**把派发元数据落到父会话的
> `subagents/agent-<id>.meta.json`（`SubagentMetadataStore`；父会话的数据目录由会话服务的
> `get_session_data_dir` 回答，`cd` 迁移转录后跟着搬，见 §3.1.6.12）。子代理收场时由结果层读回同一份
> 文件、补上终态 `status` 与 `endTime`；
> `session.children` 端点经这份文件与独立服务槽 `SubagentMetadataService`
> （`codeagent.agent.subagent-metadata`）判断哪些下级会话是子代理并取 `parentID`；响应保持契约的
> `SessionArray`（只填 `Session` 已声明字段），不再让消费方依赖整个协同服务。
> 恢复候选另有一份跨重启派发台账（`{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json`，与元数据、
> 转录同一目录，每会话 20 条终态），重启后把 Pending/Running 投影为 `Terminated` + `process_crashed` 并续命。
> **仍未落地**项（分屏成员、审批/沙箱事件、失败分类 C8、
> 通知预算等）逐行登记在 §3.1.6.12；本文其余章节保留设计原文，逐项状态以 §3.1.6.12 为准。

---

## 3.1.6.1 方案概述

> **架构标注**：任务运行时由任务注册表 `TaskJobsService`（服务 `codeagent.execution.task-jobs`，
> 槽在契约仓 `task-jobs-contracts`）提供，本子模块经 Cordis 服务槽以**必需依赖**
> （`.require::<TaskJobsService>()`）注入、由插件内适配器消费 `TaskRuntimePort` 的登记/进度/结算/终止能力；
> 该服务缺席时代次停在 `Pending`、不进入装配，没有“不登记任务”的降级形态；
> 工具注册与执行走 tool_runtime 插件（`ToolRuntimeService`），
> 子会话走 session 插件（含 `SessionApi::fork_session`），运行调度走 agent_runtime 插件。本子模块**不内联实现**
> 任务运行时、工具运行时或会话调度，只做子代理层的定义/派发/门控/结果/恢复。

### 1. 整体实现策略

子代理（Subagent）子模块是 Agent协同插件（`agent_coordination`）三子模块之一，负责回答"**谁在什么上下文中、用什么能力、以什么生命周期执行，以及结果如何回到父级**"。它是 Agent协同中最基础的执行单元：一次委托、独立上下文、结果回到父级。Agent Team 与 Workflow 均复用子代理作为执行底座——团队成员本身以"普通子代理"方式执行但拥有跨轮的团队身份；Workflow 通过 `agent()` 原语派生子代理会话。

整体实现策略：

1. **子模块形态**：作为 `crates/core/plugins/execution-and-scheduling/agent-coordination/` crate 内的
   `subagent/` 子模块存在（契约在本仓 `crates/core/contracts/agent-coordination-contracts` 的 `subagent` 模块，
   即 `subagent/type.rs` 与 `subagent/api.rs`；该 crate 与 team 同属 `agent_coordination` 一个逻辑插件）。
   **契约位置是对本设计的有意修订**：原稿写作"CodeAgentContracts 仓 `agent-coordination-contracts`"，
   实际交付落在本仓——外仓只能经默认分支 git 依赖引用，worktree 内无法编译验证。
   对外暴露 `Subagent` trait（8 个方法，见 §3.1.6.4 §2.2）、元数据存储端口
   `SubagentMetadataStore`（建出子会话后把元数据落到 `subagents/agent-<id>.meta.json`，收场时回写
   终态，见 §3.1.6.6 §1.7）与子代理领域数据结构；
   2 个恢复 REST 由本插件注册（§3.1.6.6 §2），事件侧 `task.*` 由任务注册表发射、本插件补
   13 类 `team.*`（§3.1.6.6 §3）。
   内部按 定义层/派发层/执行层/结果与生命周期层/恢复层 五层叠加组织，每层暴露一个内部 trait，
   由 `SubagentCoordinator`（持 `SubagentPorts`）聚合结构持有。关键技术选型详见 §3.1.6.2。
2. **子代理作为工具注册到 Tool Runtime（核心机制）**：子代理以 `ToolDefinition`（工具名 `Agent`，
   执行体直接在定义内）注册到 `ToolRuntimeService`（只用 `ToolCatalog::register`；不再有
   `register_execution`/`ToolExecutionBinding`）。
   agent-loop（主代理）/ workflow（`agent()` 原语）在工具阶段由 Loop 统一执行
   `prepare → execution_mode → invoke`：prepare 校验名称/参数并走 guard/审批链；invoke 落到 `Agent` 工具
   的执行体，它调 `Subagent::dispatch(input, caller)` 做真正的派发（定义解析/门控/模型选择/子会话创建/
   三态执行/结果回传）。subagent 特有门控（嵌套深度/会话并发/模型选择等）在 `dispatch()` 内部闭环，
   不放 Tool Runtime guard（guard 只能拒绝且无实例状态，放不下有状态计数）。
   三态共用同一派发入口，只在“是否等待 `wait_submission`、是否登记任务、`create_session` 还是 `fork_session`”上分叉。
3. **模块边界**：子模块对外只暴露三块内容——`Subagent` trait 的 8 个方法（派发/终止/续命/恢复/查询）、子代理领域数据结构（`SubagentTask`/`DispatchInput`/`DispatchResult` 等）、以及两个服务槽：`AgentCoordinationService`（`codeagent.agent.coordination`）持子代理与团队端口，`SubagentMetadataService`（`codeagent.agent.subagent-metadata`）只持元数据存储端口（供 `session.children` 等只读消费方使用）；内部定义解析/门控/执行/通知/恢复等实现细节不通过契约暴露。团队工具与 7 条 REST 同样经该服务槽背后的同一份领域实现（§3.1.6.6）。
4. **与任务运行时的交互（本轮已接通）**：子模块经 Cordis 服务槽注入 `TaskJobsService`
   （槽在契约仓 `task-jobs-contracts::services`，`Service::NAME = codeagent.execution.task-jobs`），
   插件内用适配器 `ports/task_jobs.rs::TaskJobsRuntime` 把它映射成领域端口 `TaskRuntimePort`；
   它是 `inject` 里与另外八个上游服务并列的**必需依赖**（`.require::<TaskJobsService>()`），
   宿主没有发布该服务时协同插件的代次停在 `Pending`、不进入 `apply`——不发布
   `AgentCoordinationService` / `SubagentMetadataService`、不注册任何工具与 REST，
   因此**不存在**“后台请求降级为同步执行”这种装配形态。接通后的行为：
   后台子代理登记真实任务后立即返回，继承型先分叉再登记；两者的终态都由**在途 activation 表**
   （`subagent/execution/activation.rs`）等待 `wait_submission` 后结算，因此任务不会停在 `Running`；
   代次退出时台账取消并 join 全部监控任务。同步子代理不登记任务（跟随父回合，不独立生命周期）。

5. **与团队/workflow 的关系**：子代理是三者中最基础的执行单元，被 Agent Team 与 Workflow 复用为执行底座。团队成员本身以子代理方式执行但拥有跨轮团队身份（团队档案 + 消息箱）；Workflow 通过 `agent()` 原语派生子代理会话（每个子代理独立上下文 + 独立工具集 + 隔离档位）。三者之间没有身份互通、没有跨模块状态共享。
6. **隔离设计**：父会话级状态（子代理任务表、派发快照、并发计数器、恢复候选）按**父会话 ID** 隔离存入
   `HashMap<SessionId, ParentSessionState>`；每个子代理本身是一个独立子会话——普通子代理
   `create_session(session_id = agent_id(UUID), parent_session_id = 父会话)`，继承型 fork 用
   `SessionApi::fork_session(父会话, ..)` 返回的会话 ID 作为 `agent_id`；子会话由 `SessionService` 持有
   （旧的 `SessionForkService` 不再是依赖），子代理模块不复制会话数据。项目级状态（代理定义缓存）按 `cwd` 隔离；进程级状态（配额常量、门控阈值、
   内置代理类型）全局只读。
7. **持久化**：子代理 = 子会话（普通子代理 `session_id = agent_id`，fork 用 `fork_session` 返回的会话 ID），
   转录由会话管理按既有格式写入；**不单独建任务输出文件**（输出=子会话转录；任务输出由任务注册表在登记时创建，位置随 `TaskRegistrationReceipt::output` 给出）。恢复候选来自**进程内派发台账**
   （不是父会话转录、不是任务运行归档）；代理定义来自
   `subagent-management`（§2.7，已实现），不再是 mock。
8. **可靠性设计**：Rust 侧 panic 由运行时以 `JoinError → WorkerFaulted` 收敛，不用 `catch_unwind` 包裹业务；
事件发布失败仅日志记录、不阻塞主流程（fire-and-forget）；恢复逐个调用，单个失败不影响其余。

### 2. 实现要点

1. **功能等价迁移**：重构后保持需求规格中 F-SA-01~13,16 全部功能点行为不变——接口契约（2 个恢复接口）、SSE 事件（task.started/task.progress/task.notification/task.subagent_idle/message.part.delta 5 类）、状态机（待运行/运行中/已完成/失败/已终止五态）、优先级链（路由/定义来源/模型/隔离/同步后台/权限提示六链）、门控阈值（嵌套深度 5/会话并发 10/并行工具 10）等完全兼容。
2. **三形态执行**：**同步子代理**（父回合阻塞等待；已实现）、**后台子代理**（立即返回标识、完成通知回流；
   本轮已接通真实任务登记）、**继承型 fork**（继承父消息+系统提示、强制后台、仅交互式会话，
   判定见 §5.7；本轮经 `SessionApi::fork_session` 真实分叉）。三态由派发层按同步与后台
   优先级链决定。**没有降级装配形态**：`TaskRuntimePort` 只有 `TaskJobsRuntime` 一个实现，
   `is_available()` 恒为 `true`（被构造出来就是“注册表在位”的证据），后台与继承型都走真实登记；
   执行层（派发/后台/继承型/成员台账）仍会读 `is_available()`，那是端口自述能力，不是降级开关。
   **嵌套约束**：子代理内部只能派生**同步**子代理；嵌套层显式 `run_mode=background` 或 fork 一律拒绝
   （`NestedAsyncSubagentNotAllowed`），不静默降级。
3. **派发门控**：嵌套深度 5 层（`CODEAGENT_MAX_NESTED_AGENT_DEPTH` 可配）/ 会话并发 10
   （`CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` 可配）/ 单次并行工具调用 10
   （`CODEAGENT_MAX_PARALLEL_TOOL_CALLS` 可配）；深度或并发超限拒绝启动，不创建任务，返回当前值与上限；
   并行工具调用超限排队执行而非失败。
   - **深度口径（C2）**：以父任务派发时记录的 `depth + 1` 为主（主会话=0）；任务表缺失时沿会话
     `parentID` 链推导兜底；两者冲突取父链结果并记 WARN。子会话 `parent_session_id` 必须指向父 agent 的子会话。
   - **工具暴露（C3）**：非 fork 且 `depth < 上限` 时，若 `tool_policy.allow` 为 `Some`，自动追加 `Agent`
     （去重后排序）；`deny` 含 `Agent` 或 fork 形态不追加。
   - **全局上限（C16）**：Runtime 另有全局 `max_instances`（默认 128）；`InstanceLimit/QueueFull` 是容量拒绝，
     不伪装成深度/并发超限。`InstanceLimit` 有独立的 `instance_limit` 错误码，派发工具据此告诉模型
     停止重复派发；`QueueFull` 仍归入运行失败。
   - **并发/嵌套计数归属**：计数由派发层的 `DispatchGate` 自持——一张
     **每父会话**台账（运行中子代理数）加一张**每子代理深度**台账；不再由任务注册表维护
     `reserve_slot/release_slot`。任务注册表接通后，配额在登记簿 `start` 内按 `owner`（父/leader 会话）
     结算，端口不表达 `QuotaReservation`；`task.subagent_idle` 由任务注册表在并发计数归零时发出，
     本模块不自行发射。
   - **并行工具调用上限**：不在本模块门控内。单次并行工具调用上限归 `ToolRuntimeService::execution_mode`
     与宿主调度；本模块不另设常量、也不排队。


4. **定义来源优先级（subagent-management 已落地）**：`Builtin > Plugin > Project > User`；同名定义按该顺序取
   最高一份，同一来源内按 provider `priority()` 降序、再按注册顺序裁决。文件来源只认 `.cac/agents` 下直接存放的
   `.md`（项目级 `<cwd>/.cac/agents`、用户级 `~/.cac/agents`），frontmatter 声明元信息、正文即系统提示；
   无名称/非法/超限/符号链接的文件跳过，不阻塞其它定义；`Plugin` 来源是本期预留的注册口。
5. **模型解析（C6，本轮四类取值 + effort）**：① `inherit` → 不提交模型目标（`AgentOptions.model = None`）；
   ② `provider/model`（如 `zhipu/glm5.4`）→ 按**第一个** `/` 拆成 provider 与模型标识，模型标识可再含
   `/`（`openrouter/anthropic/claude` 合法），任一段为空报 `MissingField`；③ 裸模型名（如 `glm5.4`，无 `/`）
   → 运行期 `ModelRef { provider: "", .. }`，空串表示"未指定"，由模型接入层在作用域内按唯一性解析；
   ④ 角色别名 `smallModel/mainModel/deepModel/vlModel` → **协同层派发前**用 `ModelSelector::resolve_role`
   按调用方会话作用域换成具体 `provider+model`（解析失败即派发失败，不回退默认模型）。
   `effort` 映射到 `ModelRef.reasoning_effort`。解析发生在 `create_session`/`run_agent` 之前；调用参数
   （显式 `ModelRef`）最高优先。多 owner 部署前再定 session 级解析或由宿主传递 owner。


6. **权限逐次判定（A5/C17）**：父级调 subagent 这一次由 Tool Runtime 的 guard/审批插件裁决；子代理运行中
   每次工具调用由 Loop 以 `(子代理 agent_id, 子会话 id)` 重新铸造 `TrustedCaller` 走同一条链，父级
   "已批准"不复用；后台无界面时 ask 绑定无应答方 → **拒绝**，不得默认放行。权限模式 6 档
   （default/acceptEdits/plan/auto/bypassPermissions/dontAsk）经 `create_session.permission_mode` 设到子会话；
   **继承规则**：定义 `permissionMode` > 父会话当前模式 > `default`，ask 不可用时不自动降级到 bypass。
7. **恢复与续命**：运行中续命（收消息继续，不新建任务）/ 停止后恢复（沿用原身份与上下文；台账缺失——从未登记、已被每会话 20 条上限淘汰、或子会话转录不存在——返回 `SessionRecordMissing`，记录不是已停止状态返回 `Internal`）/ 批量恢复（子代理端口 `batch_recover`：读持久化台账筛候选→逐个从中断点续跑，经 `session.resumeSubagent` REST 暴露）。进程重启后，上一进程遗留的 `Pending`/`Running` 投影为 `Terminated` + `process_crashed`，会出现在候选里并可续命；上游失败分类（`rate_limit` 等）待 C8 跟进。恢复后形成新执行过程，再次终态按结果通知规则处理。**不存在** `AlreadyAbandoned`/`Expired` 这两个错误变体。
8. **通知去重与预算（A1/A3）**：去重规则（一个任务一次终态最多一条通知、回退放弃/已同步返回不重复）
已由任务注册表"首个终态生效"保证；**预算**规则（每轮 5 条/32000 字符、硬上限 200/160000）需要附件注入侧
按轮计数，本轮未做，保留为需求（见 §3.1.6.12）。

---

