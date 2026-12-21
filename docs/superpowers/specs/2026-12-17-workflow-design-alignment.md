# Workflow 系统设计与当前仓库实现的对齐评审

> **约束（本评审的硬边界）**：对外暴露面与对外呈现的功能一律不改——HTTP v2 的 7 个操作及其请求/响应、wire DTO、`task.*` 事件字段、`Workflow` 工具入参与脚本可写选项（含 `isolation` 的 `shared` / `readonly` / `worktree` 三档）、用户可见行为（放行询问、已启动回执、阶段进度、终态回执、中止/跳过/重试、续跑）全部保持设计现状。本评审只做两件事：
>
> 1. **A 类**：设计文本对齐已冻结的外部面（不动契约、不动功能，只把文档写准、写全、写清映射）；
> 2. **B 类**：外部面不变的前提下调整**内部实现设计**（模块归属、端口复用、限流位置、任务登记粒度、存储与生命周期）。
>
> 确实需要改动外部面的诉求单列 **C 类**，本次不纳入，仅记录。
>
> **评审对象**：`CodeAgentDesign/system_spec/内核/执行与调度/内置循环编排/系统设计-内核-执行与调度-内置循环编排-工作流.md`（§5.1，592 行），以及被牵连的 `…子模块设计.md` §1.1 / §2.4 / §3。
>
> **事实基线**：本仓的 Workflow 运行时尚未落地——没有 workflow 插件 crate、没有 `Workflow` 工具、没有 HTTP handler、没有脚本沙箱。因此下文"仓库实现"指**已冻结的契约**与**现行插件/端口事实**，不指运行行为。wire DTO 以 `Cargo.lock` 锁定的 CodeAgentContracts 版本（`fcf67ed`）为准。

---

## 1. 结论摘要

| 类别 | 条数 | 含义 | 是否改外部面 |
| --- | --- | --- | --- |
| A 类 | 9 | 设计文本与冻结契约/事件/状态词表的口径不一致，补条款或改措辞 | 否 |
| B 类 | 13 | 设计的外部承诺保留，内部实现方式需要按现行插件/端口重构 | 否 |
| C 类 | 2 | 诉求本身要求扩展或改变外部面，本次不纳入 | 是（故不做） |

一句话结论：**设计的外部画像基本成立，问题是"内部怎么实现"与"文档写没写准"两件事。**

- 设计把"隔离"当成一个三值枚举，仓库里它是"是否 worktree + 工具白名单 + 权限模式"的组合（B2）；
- 设计假设派发层会排队，仓库门控满额直接报错，因此排队责任必须落在 workflow 运行器内部（B4）；
- 设计假设子代理派生是"另起一套"，实际必须复用 `Subagent` 端口与其 depth/门控规则（B1、B3）；
- 设计的 7 个接口、事件字段、模板元数据字段与冻结契约存在若干"文档没写、字段没映射"的缝（A1–A9）；
- 结构化输出、脚本放行、预算、产物持久化在仓库里没有对应能力，需要作为内部建设项明确下来（B6、B7、B9、B11）；
- 跨单元交互只经 Cordis 服务与事件：Workflow 不 import 任何其他插件的实现，也不把别的单元的端口当作自己的依赖（B13）。

---

## 2. 边界与口径

### 2.1 冻结对象（不得修改）

| 面 | 冻结内容 | 依据 |
| --- | --- | --- |
| HTTP v2 | 7 个操作：`GET /workflow/templates`、`GET /workflow/list`、`POST /workflow/{workflowName}/run`、`GET /workflow/{runId}`、`POST /workflow/{runId}/abort`、`POST /workflow/{runId}/agents/{agentId}/skip`、`POST /workflow/{runId}/agents/{agentId}/retry`；scope `workflows:read` / `workflows:write`；仅对内 | [core-openapi/src/v2/workflow/mod.rs](crates/core/contracts/core-openapi/src/v2/workflow/mod.rs#L1-L24) 及各操作文件 |
| 传输 DTO | `WorkflowInfo`、`WorkflowRunArtifact`、`WorkflowRunsListResponse`、`WorkflowRunResponse`、`WorkflowRunDetail`、`WorkflowPhase`、`WorkflowBudgetSummary`、`WorkflowAbortResponse`、`WorkflowSkipAgentResponse`、`WorkflowRetryAgentResponse` 的字段与可选性 | 契约仓 `core-wire::requests::workflow`、`core-wire::responses::workflow` |
| 事件 | `task.started` / `task.progress` / `task.notification` / `task.subagent_idle` 的名称与字段 | 契约仓 `core-wire::events::task` |
| 工具面 | `Workflow({ script | scriptPath | name, args })` 的入参形状；`agent()` 的选项集合与 `isolation` 三档 | 设计 §F-WF-03 / §F-WF-04 |
| 用户可见行为 | 放行询问与"确认后比对脚本未变"、已启动回执、阶段进度、终态回执、中止/跳过/重试、按前缀续跑 | 设计 §5.1.3.1、§5.1.3.3 |

### 2.2 允许改动

- 设计文档的措辞、补充条款、字段映射表、内部协作说明；
- 内部实现设计：插件/模块归属、端口与 Service 槽的使用、限流位置、任务登记粒度、脚本发现与加载器、存储布局、取消链、预算来源、校验器形态；
- **内部契约**（CodeAgentContracts 与 `crates/core/contracts/` 下的端口/DTO）：属于实现设计的一部分，可以增改字段；但一旦某个字段经上面 4 个冻结面暴露出去，就不再回退。

### 2.3 证据口径

行号随代码变化，引用只用于评审；落地时以符号名为准。外部契约仓的引用只给 crate 与符号，不给本机路径。

### 2.4 解耦口径：跨单元只经 Cordis 服务与事件

Workflow 与其他插件**不建立代码级耦合**，只建立"服务槽 + 事件"两种运行时关系：

- **依赖方向单向**：Workflow 只依赖 Cordis SDK、自身契约（`workflow-contracts`）、**已发布的跨单元契约**（各 `<单元>-contracts` 里的 Service 槽与领域端口类型，如 `subagent-contracts`、`task-jobs-contracts`、`context-management-contracts`）、公共运行时槽（`core-runtime-services`，如 HTTP 监听）与传输 DTO（`core-wire`）；**不 import 任何其他插件的实现模块**。其他插件不得依赖 Workflow 的实现，只能依赖其契约。
- **能力经服务引用获取**：一律 `ctx.get::<…Service>()` + `call`/`call_async`，不持有其他插件内部对象的 `Arc`；服务缺席时按"能力探测"处理（`is_available` 风格的只读判断），而不是靠调用失败去发现。
- **状态变化经事件**：需要对方感知的只发/订阅事件；**不用事件做请求与响应**，也不用轮询去读对方内部状态。取消这类命令走"注册时提供闭包"的回调，不由 Workflow 轮询。
- **失败语义稳定**：服务缺席是装配期确定的事实，必须在受理前拒绝并给出稳定分类；不得"先受理再降级"，尤其不得把后台运行降级成阻塞父回合的同步运行。

| 能力 | Service 槽 | 发布方 | Workflow 用法 | 缺席时的降级 |
| --- | --- | --- | --- | --- |
| 子代理派发/终止/查询 | `codeagent.agent.subagent` | `subagent` | 经服务引用调 `dispatch` / `terminate` / 结果查询 | 不注册 `Workflow` 工具（没有派发能力，脚本无意义） |
| 任务运行与取消 | `codeagent.execution.task-jobs` | `task-jobs` | 登记运行任务、回报进度、终态结算、登记取消闭包 | 受理前拒绝（`Unavailable`），不降级为阻塞式同步运行 |
| 会话 worktree | `codeagent.context.session-worktree` | `session-management` | 建/收 `wf_<runId>-<key>` 工作树 | `worktree` 档在派发前拒绝；`shared`/`readonly` 不受影响 |
| 权限询问与规则 | `codeagent.approvals.runtime`、`codeagent.permission.*` | 权限与审批 | 放行询问、规则读写、matcher 注册 | 非命名脚本无法放行 → 拒绝运行 |
| 工具注册 | `codeagent.tool.runtime` / `codeagent.tool.catalog` | 工具运行时 | 注册 `Workflow` 工具与结构化返回工具 | 工具不可用 → 插件停用 |
| HTTP 路由 | `codeagent.http_server` | `http-server` | 动态声明 7 条路由与 scope 清单 | 仅 REST 不可用；工具入口不受影响 |
| 事件 | Cordis 事件总线 | 任务运行时/运行时公共事件 | 发 `task.*`、订阅自己关心的通知 | 进度不可见；运行本身不受影响 |

- 外部事件面维持设计 §F-WF-19 的现状：复用 `task.*`，不新增 `workflow.*` 对外事件；Workflow 自己的运行快照事件只走 Cordis 内部总线，供测试与观测订阅，不进入对外 SSE 契约。

---

## 3. 事实基线

### 3.1 Workflow 在本仓的既有形态

| 形态 | 位置 | 现状 |
| --- | --- | --- |
| 7 个 v2 操作 | [core-openapi/src/v2/workflow](crates/core/contracts/core-openapi/src/v2/workflow/mod.rs#L1-L24) | 仅契约，没有 handler；http-server 无 `/workflow` 路由 |
| 请求/响应 DTO | 契约仓 `core-wire` | `WorkflowRunResponse` 只有 `{workflowName, status:"running", input, session_id}`；`WorkflowRunArtifact`/`WorkflowRunDetail` 才带 `runId`、`scriptPath`、`journalPath`、`transcriptSubdir`、`outputPath` 等 |
| 事件字段 | 契约仓 `core-wire::events::task` | `task.started` 有 `workflow_name`、`run_id`；`task.progress` 有 `workflow_progress`（无类型约束的 JSON 数组）；`task.notification` **没有** workflow 字段 |
| 任务种类 | [ports.rs](crates/core/contracts/subagent-contracts/src/ports.rs#L91-L99) | `TaskKind::LocalWorkflow` 已定义，注释写明"预留取值，工作流侧接入前不会出现" |
| 插件清单 | [manifest.rs](crates/core/plugins/tools-and-extensions/plugin-management/src/manifest.rs#L25) | `workflows/` 已支持声明，但目前只被回显（[http/mod.rs](crates/core/plugins/tools-and-extensions/plugin-management/src/http/mod.rs#L284)），无加载器 |
| worktree 命名 | [slug.rs](crates/core/contracts/git-contracts/src/slug.rs#L91-L130) | `wf_<runId>-<key>` 生成与清理白名单已存在，无调用方 |
| ACP 错误名 | [events.rs](crates/core/plugins/interfaces-and-services/acp-integration/src/agent/events.rs#L53) | 已预留 `WorkflowAbortError` 的归类 |

### 3.2 相邻能力已发生的结构变化

- Agent协同已拆为 `subagent` 与 `agent_team` 两个 L2（提交 `312859c34`，[plugin-boundaries.md](docs/plugin-boundaries.md#L88-L89)）；`execution_plans` 是只交付 goal 的 MVP L2（[plugin-boundaries.md](docs/plugin-boundaries.md#L87)）。
- 子代理派发是阻塞式端口方法：同步形态在 `dispatch` 内等到子代理结束；嵌套层（depth > 0）请求异步直接拒绝（[dispatch/mod.rs](crates/core/plugins/execution-and-scheduling/subagent/src/subagent/dispatch/mod.rs#L150-L152)）。
- 并发门控按"父会话在途 execute 数"计数，满额**直接返回 `ConcurrencyExceeded`**，不排队（[gate.rs](crates/core/plugins/execution-and-scheduling/subagent/src/subagent/dispatch/gate.rs#L347-L370)），默认 10，可由 `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION` 调整（[env_access.rs](crates/core/plugins/execution-and-scheduling/subagent/src/env_access.rs#L1-L11)）。
- 任务登记簿在 `start` 即置 `Running`，按 owner 会话校验 `max_running_per_session`，超限返回 `QuotaExceeded`（[registry.rs](crates/core/plugins/task-jobs/src/plugin/jobs/registry.rs#L575-L590)）；`TaskStatus` 没有 `Pending`（[ports.rs](crates/core/contracts/subagent-contracts/src/ports.rs#L240-L256)）。
- 隔离只有一档：`DispatchInput.isolation: Option<IsolationMode>`，`IsolationMode` 仅 `Worktree`（[type.rs](crates/core/contracts/subagent-contracts/src/subagent/type.rs#L104-L115)）；worktree 由 `SubagentWorkspacePort` 建立与收尾（[workspace.rs](crates/core/contracts/subagent-contracts/src/workspace.rs#L60-L84)），slug 固定 `agent-a<7hex>`（适配器固定传 `None`，[session_worktree.rs](crates/core/plugins/execution-and-scheduling/subagent/src/ports/session_worktree.rs#L55-L77)）。
- 只读是能力级工具策略与权限模式的组合：`ToolPolicy{allow, deny, allow_background}`（契约仓 `agent-runtime-contracts`）与 6 档权限模式（[dispatch/mod.rs](crates/core/plugins/execution-and-scheduling/subagent/src/subagent/dispatch/mod.rs#L254-L267)）；`plan` 模式"只读→Allow、写→Deny"（[permission-framework.md](docs/permission-framework.md#L66-L74)）。
- 模型面工具被冻结：`Agent` 不允许模型指定 model / 权限模式 / cwd / 工具策略 / 隔离（[agent_tool.rs](crates/core/plugins/execution-and-scheduling/subagent/src/tools/agent_tool.rs#L163-L175)）。
- 资产体系已有 frontmatter 策略字段：`argument-hint`、`allowed-tools`、`disallowed-tools`、`model`、`effort`、`version`、`disable-model-*`、`user-invocable`（[policy.rs](crates/common/extension-assets/src/policy.rs#L84-L136)）。

---

## 4. A 类：设计文本对齐（不动契约、不动功能）

> 每条格式：**设计位置** → 冻结面事实 → 文本调整 → 明确不改什么。

### A1 §F-WF-18 接口表补"鉴权与参数"两列

- 事实：7 个操作都带 scope（`workflows:read` / `workflows:write`）、都标记 `.internal()`；`templates`、`list`、`get` 带 `directory` 查询参数，`run` 带 `session_id` 必填与 `args`（字符串）/`directory` 可选参数。
- 文本调整：接口表增加"鉴权 scope""必填/可选参数"两列，并注明"字段级定义以契约为正本"。
- 不改：操作集合、路径、方法、scope 取值、字段类型。

### A2 §UC-WF-01 / §F-WF-09 的"已启动回执"归位

- 事实：`WorkflowRunResponse` 只有 `{workflowName, status:"running", input, session_id}`，没有 `runId`/产物路径/续跑命令；这些信息在 `task.started` 的 `run_id` 与 `WorkflowRunDetail` 上。
- 文本调整：把"回执"拆成三处承载——工具结果（模型侧）给运行标识与产物位置摘要；`task.started` 事件带 `run_id`；REST 受理响应按冻结形状只表示"已提交执行"。§F-WF-09 的"响应必须包含"改为"受理后可获得"，并按通道列明。
- 不改：用户可见功能（仍能立刻拿到运行标识、产物位置、续跑命令），REST 字段不动。

### A3 §F-WF-01 / §F-WF-16 / §UC-WF-08 模板元数据口径

- 事实：`WorkflowInfo` 暴露 `name`、`description`、`argumentHint`、`source`、`version`、`aliases`、`allowedTools`、`disallowedTools`、`model`、`isHidden`；除前两项外全部可选。设计只写"名称、描述、阶段、来源"，且 §F-WF-02 的 `meta` 只有 `name/description/phases/patterns`。
- 文本调整：补"模板元数据"小节，逐个字段说明填充口径：`source` 必填（由发现档位推导，取值与 7 档来源一一对应）；`phases` 不在列表里（属运行详情）；`patterns` 透传为 `patternHints`；其余可选字段按"能从脚本/来源推导就填、否则留空"处理，并写清"留空不是错误"。
- 不改：`meta` 字面量的字段集合、模板列表字段集合。

### A4 §F-WF-13 / §5.1.3.3 状态词表

- 事实：对外状态只有 `running`（受理响应）与终态 `completed` / `failed` / `stopped`（`task.notification.status`）；`TaskStatus` 无 `Pending`；`skipped` 是 workflow 自己的代理状态，没有对外枚举。
- 文本调整：给出"设计中文三态 ↔ 对外取值"的映射表；明确"受理即运行中，没有排队态"；明确"被跳过的代理以 `skipped` 记录在运行详情里，对外不作为任务状态"。
- 不改：状态取值、事件字段、`WorkflowRunResponseStatus` 仅 `running` 的事实。

### A5 §F-WF-19 事件字段归属

- 事实：`workflow_name` / `run_id` 只在 `task.started` 与 `task.progress` 上；`task.notification` 只有 `sessionID`、`task_id`、`agent_type`、`tool_use_id`、`status`、`output_file`、`summary`、`usage`、`foreground`、`cancelled`；`task.subagent_idle` 只有 `sessionID`、`parent_session_id`、`running_subagents`。
- 文本调整：事件表按"真实字段"重写；补"终态通知按 `task_id` 关联，不带 `run_id`"与"`cancelled` 与该任务被中止一致"两条；`workflow_progress` 标注为"元素结构由实现定义，不在 HTTP 契约内"。
- 不改：事件名、字段集合、枚举。

### A6 §F-WF-09 五类产物与契约字段的映射

- 事实：`WorkflowRunDetail` 有 `scriptSnapshot`、`journalPath`、`outputPath`、`transcriptSubdir`、`phases`、`patternHints`、`budget`、`cacheHits`、`childWorkflowCount`、`workflowProgress`、`result`、`error`；列表项 `WorkflowRunArtifact` 没有 `scriptSnapshot`/`outputPath`/`resumeFromRunId`。
- 文本调整：产物表加"契约字段"列；明确"列表与详情暴露的产物不同"；明确输出文件"每运行一个、终态整体写一次"对应 `outputPath` 与 `is_resume` 的关系。
- 不改：产物种类、写入时机、字段名。

### A7 §F-WF-14 / §F-WF-15 / §UC-WF-07 取消来源

- 事实：取消来源只有四种：`Parent` / `User` / `Shutdown` / `Crash`（[ports.rs](crates/core/contracts/subagent-contracts/src/ports.rs#L286-L301)）。
- 文本调整：设计的"开始前 / 执行中 / 检查点"三种场景改为取消来源的子分类（映射表），并说明"进程重启后的遗留运行按 `Crash` 补记，不重放脚本"。
- 不改：用户可见的三类取消语义、幂等取消。

### A8 §F-WF-04 选项与内部字段的映射

- 事实：`agent()` 的外部选项（`label`/`key`/`phase`/`schema`/`model`/`agentType`/`allowedTools`/`disallowedTools`/`isolation`/`cwd`/`timeoutMs`）在内部对应 `DispatchInput`、`AgentPresenter`、`ToolPolicy`、`IsolationMode` 等不同层。
- 文本调整：加一张"外部选项 → 内部落点"的映射表（内部字段名可出现在设计文档，因为它们不是对外面），并写明 `agentType` 未命中定义时报错且列出可用类型（与子代理定义来源优先级一致）。
- 不改：选项名、取值域、`isolation` 三档。

### A9 §5.1.5 与子模块总览 §1.1 / §2.4 / §3 的依赖对象

- 事实：设计写"复用 Agent协同（agent_coordination）子模块"，该模块已拆为 `subagent` 与 `agent_team`。
- 文本调整：改为"复用子代理单元（subagent）的派发端口与工具装配"，并声明与团队单元（agent_team）零依赖；子模块总览 §1.1 / §2.4 / §3 同步。
- 不改：对外能力与接口。

---

## 5. B 类：内部实现设计（外部面与功能不变）

### B1 模块归属与依赖接线

- **设计位置**：§5.1.1（"对应 execution_plans 插件"）、§5.1.5。
- **外部承诺**：Workflow 作为内置循环编排子模块的一个侧面，与 Goal / Loop / Cron 同属一套能力；对外不可见装配细节。
- **内部设计**：
  - 按"每个已交付 L2 唯一一个 crate、组件合并保留职责模块"的规则，workflow 是 `execution_plans` L2 内的职责模块（与现有 goal 模块并列），不新开 L2；若要新开 L2，则必须同步插件清单与边界门禁，属于组织决策，不建议在本次设计里改。
  - **依赖面收缩到"服务 + 契约"**：Workflow 只依赖 Cordis SDK、`workflow-contracts`（自己的端口/Service 槽/传输 DTO）、各单元**已发布的契约类型**（服务槽与领域端口，如 `subagent-contracts`、`task-jobs-contracts`、`context-management-contracts`）、`core-runtime-services` 与 `core-wire`；派发、任务登记、worktree、权限、工具注册、HTTP 路由全部经服务引用调用（见 §2.4 总表），**不 import `subagent`、`task-jobs`、`session-management`、`authorization-and-approval` 等插件的实现模块**。
  - **不搬迁别人的端口**：`TaskRuntimePort`、`SubagentWorkspacePort` 等属于各自单元的契约，Workflow 不要求把它们搬到中立单元；Workflow 自己的端口（派发许可证、运行快照存取、结构化返回）定义在 `workflow-contracts`，由组合根在装配时用适配器接到对应服务槽。
  - **反向依赖为零**：其他插件不认识 Workflow 的类型；需要感知运行状态时只消费 `task.*` 事件或 Workflow 发布的内部事件，不 import Workflow 实现。
  - **契约演进**：跨单元只共享"已发布契约类型"（版本化、可独立演进）；若某个服务槽的入参/出参形状不适合 Workflow，优先在 Workflow 侧加适配，而不是改对方契约。
- **影响**：装配顺序与依赖方向；无对外变化。

### B2 隔离三档的内部实现（保留三档，换实现方式）

- **设计位置**：§F-WF-06（三档表）、§F-WF-04（`isolation` 选项）。
- **外部承诺（原样保留）**：`shared` 共享工作目录与工具集；`readonly` 能力级拒绝写入类与派生类工具并追加只读提示；`worktree` 建独立工作树、按是否有变更保留或清理。
- **内部设计**：不把"隔离"建模成一个三值枚举，而是建模为一个**执行画像**，三档是其三个预设：

  | 外部档位（不变） | 内部画像 |
  | --- | --- |
  | `shared` | `isolation = None` + 工具策略与权限模式继承定义/调用方 |
  | `readonly` | `isolation = None` + `ToolPolicy.allow` = 只读工具白名单、`deny` 含写入类与 `Agent` 等派生工具 + 权限模式 `plan`（写→Deny）+ 追加只读提示 |
  | `worktree` | `isolation = Some(Worktree)` + 工具策略与权限模式继承（收尾按"有无未提交变更"保留或删除） |

  实现要点：
  - 只读的"能力级"由**工具白名单**保证——不在 `allow` 里的工具根本不进入模型可用工具清单，这与仓库现行的 `ToolPolicy` 语义一致（契约仓 `agent-runtime-contracts::ToolPolicy`）；
  - `plan` 权限模式做第二道防线：即使白名单配置有误，写入仍被 `Deny`（[permission-framework.md](docs/permission-framework.md#L66-L74)）；
  - 白名单与脚本显式传入的 `allowedTools`/`disallowedTools` 叠加时，按 `deny` 覆盖 `allow` 处理（与仓库 `ToolPolicy` 的既定优先级一致），并在设计里写死这条优先级；
  - 对外仍只接受三档取值，内部画像不暴露；"只读 + worktree"这类组合**不**作为新选项开放（那属于 C 类）。
- **"只读代理跑测试"的降级口径（外部行为不变）**：
  - 只读代理确实拿不到命令类工具，因此"跑测试"在能力上不可达；
  - 设计要求它"只报告未执行"——内部实现必须让这个结论可观察：返回结构化说明"未执行 + 本应执行的命令 + 建议由父级或后续非只读验证代理执行"，不得给出通过/失败判断；
  - 脚本侧配套约束保留：做命令验证的分支不得声明只读（§F-WF-17 已写，§F-WF-06 补一句交叉引用即可，属文本补充）。
- **影响**：`DispatchInput` 仍只有 `Option<IsolationMode>`；三档的解析、预设与校验落在 workflow 运行器内部；子代理单元不需要新增档位。

### B3 派发形态与嵌套深度

- **设计位置**：§F-WF-03（`agent` 原语）、§5.1.3.3 ⑥。
- **外部承诺**：每个 `agent()` 派生一次独立子代理会话，结果独立记录；工作流跨轮次在后台推进。
- **内部设计**：
  - 脚本宿主是主会话（depth 0），每个 `agent()` 是 depth 1 的**同步派发**：经 `codeagent.agent.subagent` 服务引用调 `dispatch`，方法内等到子代理结束再返回，正好满足"结果直接交回脚本"的语义；Workflow 不持有子代理插件的任何对象，只持有服务引用。
  - workflow 运行器自身登记为一个后台任务（`TaskKind::LocalWorkflow`，见 B5），脚本在新任务里继续跑，因此"跨轮次"由**运行任务**保证，而不是由子代理形态保证；
  - 子代理单元对 depth > 0 的异步请求直接拒绝（[dispatch/mod.rs](crates/core/plugins/execution-and-scheduling/subagent/src/subagent/dispatch/mod.rs#L150-L152)）；因此运行器派发子代理时不得请求后台或 fork 形态，只能同步；这条是"服务契约的既有语义"，Workflow 只消费、不改动；
  - 设计未定义"Workflow 工具被一个子代理调用"的语义（那时 depth ≥ 1）。这是未定义边界而非既有功能，建议在文档里标注"仅主会话发起"，不改变任何已承诺行为；若要支持，属 C 类另议。
- **影响**：运行器与子代理单元之间只走同步派发；无对外变化。

### B4 并发：排队责任落在 workflow 运行器

- **设计位置**：§F-WF-05（双层限流、1000 上限、常量并发）。
- **外部承诺**：单运行 ≤ 1000 个代理；并发是常量上限；超过单次运行上限显式报错，不静默丢弃；`pipeline` 的 item 级限流与全局并发叠加。
- **内部设计**（不读对方内部配置，也不改对方契约）：
  - 子代理门控满额是**报错**而不是等待（[gate.rs](crates/core/plugins/execution-and-scheduling/subagent/src/subagent/dispatch/gate.rs#L347-L370)），且上限按父会话在途 execute 计、默认 10。因此 workflow 的"全局并发位"必须由运行器自己实现成**准入队列**：请求先进入运行器队列，拿到运行器许可后才经服务调 `dispatch`；
  - `ConcurrencyExceeded` 是**单次派发被拒**，不是分支失败：运行器对可重试的拒绝做有界退避重试（同一 `key` 不重复记账），只有超过重试预算才把该代理判失败并给出稳定错误码；
  - 运行器并发常量取自身配置（Workflow 自己的环境声明，如 `CODEAGENT_WORKFLOW_MAX_CONCURRENCY`），**不查询**子代理门控的当前值；默认取保守值（≤ 10），由部署方按需调整。这样既不新增跨单元只读查询，也不会因对方改配置而静默改变行为；
  - `pipeline` 的 item 级限流在运行器内与全局队列叠加，叠加后仍只有"运行器许可 + 门控槽位"两道；
  - "≥1000 报错、配额使用量写入运行快照"保持设计原文，位置在运行器受理阶段。
- **影响**：只动运行器内部调度；外部错误码与上限语义不变，跨单元依赖为零。

### B5 任务登记粒度与 `TaskKind::LocalWorkflow`

- **设计位置**：§F-WF-19（"复用 `task.*`，`task_type="local_workflow"`"）、§F-WF-10、§F-WF-14。
- **外部承诺**：一次运行是一个可查询、可通知的任务；跳过/中止动作能作用于单个代理。
- **内部设计**（只经 `codeagent.execution.task-jobs` 服务槽，不 import 任务插件与适配器）：
  - **只登记运行任务，不为每个代理登记任务**。理由：登记簿按 owner 会话限制并发任务数（[registry.rs](crates/core/plugins/task-jobs/src/plugin/jobs/registry.rs#L575-L590)），1000 个代理逐个登记会先撞配额；且会产生 1000 条 `task.*` 通知，与"批量聚合进度"的承诺冲突；
  - 运行任务使用已预留的契约取值 `TaskKind::LocalWorkflow`，登记时指定生产方编号为 `run_id`，取消闭包负责"停脚本 + 取消全部在途代理"；公共层的任务适配器（`crates/common/task-jobs-adapter`，非插件）已把任意 `TaskKind` 映射为 `JobKind::Managed`，Workflow 直接复用、无需改动；
  - 单个代理的状态由运行器自己的代理表维护，通过 `workflow_progress` 聚合上报；"跳过"经 `codeagent.agent.subagent` 服务按 `agent_id` 终止，"重试"用同 `key` + `-retry-N` 新标识重新派发；
  - 运行任务进入终态时由任务运行时发一次 `task.notification`（`completed`/`failed`/`stopped`），Workflow 只负责结算；与"终态只回传一次"一致。
- **影响**：任务事件量与配额行为；无对外字段变化；无跨插件实现依赖。

### B6 结构化输出（`schema`）的实现路径

- **设计位置**：§F-WF-07。
- **外部承诺**：声明 `schema` 的代理只能通过结构化输出返回符合 schema 的对象；同一代理只允许一次；未产生时可按允许程度用 `{summary}` 兜底；非法 schema 在派生前报错。
- **内部设计**（Workflow 自建通道，不改运行/工具契约）：
  - 结构化返回工具由 Workflow 自己经 `codeagent.tool.runtime` 服务注册（与 `Workflow` 工具同一套注册路径），工具名与 JSON Schema 由运行器在**派发前**登记到该次运行的代理快照；
  - 可见性用工具目录的按调用方可见能力（`NotVisible`）收窄：只有绑定了 schema 的代理能看到并调用它；若目录只能按会话收窄，则退化为"每代理工具策略 + 处理器按 `agent_id` 校验"，两种都只动 Workflow 自己的注册与处理器；
  - 单次有效与校验在运行器内记账：同一代理第二次调用按失败处理；不符合 schema 的返回按代理失败结算；
  - 非法 schema 在派发生成阶段（调用工具之前）校验并拒绝，走"派发前报错"的既定语义；
  - 兜底 `{summary}` 只在 schema 允许时由运行器取用，并在运行详情里标注"兜底"。
- **影响**：无跨单元依赖；不改 `agent-runtime` / `tool-execution` 的既有契约，外部 `schema` 语义不变。

### B7 放行门控：权限框架 + 内容哈希

- **设计位置**：§F-WF-08、§UC-WF-03、§5.1.3.5。
- **外部承诺**：非命名脚本启动前询问用户，说明"可能派生多个子代理"；放行后重读脚本并与审查内容比对，不一致则拒绝；`always` 类放行后续不再询问。
- **内部设计**（只经权限服务槽 + 自有 matcher，不改权限插件实现）：
  - 询问走 `codeagent.approvals.runtime` 的 ask 通道（工具名 + 入参），不新造询问机制；用户的"始终允许"落成权限规则（`RuleSpec{matcher_id, parameters}`），`persist` 决定是否跨会话保留（[permission-framework.md](docs/permission-framework.md)）；
  - 规则匹配算法由 Workflow 以 Cordis 服务形式发布自己的 matcher（权限插件按 `discover_matchers` 动态发现，[get_permission_rule_matcher.rs](crates/core/plugins/agent-permissions-and-security/permission/src/contracts/services/permission/get_permission_rule_matcher.rs#L9-L33)）；matcher 解释 `{path, hash}` 参数，只有**脚本路径与内容哈希**都一致才免询问，只记路径会把"同路径换内容"误放行；
  - 权限模式语义照旧：`dontAsk` 下询问一律拒绝；`bypassPermissions` 直接放行但保留审计记录（哈希仍写入运行快照）；`auto` 无可用的自动分类实现时按拒绝处理，不能默认放行；
  - 路径白名单三个根（运行产物目录、会话存储目录、项目脚本目录）由装配方注入（`codeagent.environment.*` 与装配配置），越界即拒绝。
- **影响**：无外部变化；Workflow 只新增一个 matcher 服务与审计字段，权限插件零改动。

### B8 worktree：`wf_` 命名与收尾责任

- **设计位置**：§F-WF-06（"工作树模式由系统分配"）、§F-WF-14（资源清理）。
- **外部承诺**：worktree 代理在独立工作树里跑，结束后按是否有变更保留或清理；失败路径也要能回收。
- **内部设计**（只经服务槽，不 import 会话插件）：
  - 子代理隔离适配器固定用自动 slug `agent-a<7hex>`（[session_worktree.rs](crates/core/plugins/execution-and-scheduling/subagent/src/ports/session_worktree.rs#L55-L77)），拿不到 workflow 想要的 `wf_<runId>-<key>`；因此 **workflow 的 worktree 由运行器经 `codeagent.context.session-worktree` 服务显式传 slug 创建**（生成函数已存在，[slug.rs](crates/core/contracts/git-contracts/src/slug.rs#L91-L130)），再把该会话交给子代理派发（不请求 `IsolationMode`，避免二次建树）；
  - 能力探测在**任何会话动作之前**：服务缺席或不可用时，`worktree` 档直接拒绝，`shared`/`readonly` 不受影响；
  - `key` 取脚本里的稳定标识（`agent` 的 `key` 或序号的稳定派生），保证同名重跑不撞名；清理白名单已覆盖 `wf_<runId>-<key>`；
  - 收尾：无未提交变更→删除；有变更→保留并记录路径，交由父级或用户处理；**不在运行器内做合并**（合并属用户/后续流程，设计未承诺自动合回）；
  - 失败路径：派发被拒或脚本失败时同样收尾，避免"建了树没人认领"。
- **影响**：Workflow 多一条服务依赖（`codeagent.context.session-worktree`），无代码级依赖；无对外变化。

### B9 预算来源

- **设计位置**：§F-WF-10（"进度暴露预算"）、§5.1.3.6。
- **外部承诺**：运行详情能看到预算。
- **内部设计**：契约里 `WorkflowBudgetSummary{total,spent,remaining}` 的 `total` 是可空值。仓库没有"给一次工作流设预算"的入口，因此实现为：装配配置或调用方注入了 token 预算时填具体值，否则 `total`/`remaining` 留空、`spent` 照实累计（代理用量汇总）；超预算时按"停止派生新代理、已在途的收尾，运行按失败或中止收敛"处理，具体归入哪一种取决于是否已有产出，实现时二选一并写死在设计里。
- **影响**：无外部字段变化；需要内部定义超预算收敛动作。

### B10 跨轮生命周期与取消链

- **设计位置**：§F-WF-10（跨轮继续）、§F-WF-14（取消传播/无残留）、§UC-WF-07。
- **外部承诺**：轮次结束不取消运行；中止立即停下、无残留活跃子代理/工作树/定时器。
- **内部设计**（取消只经"闭包回调 + 服务调用"，不轮询、不订阅控制信号）：
  - 运行任务登记时向 `codeagent.execution.task-jobs` 服务给出取消闭包，`CancelOrigin` 四源分别映射：`User`（用户点中止）、`Parent`（父会话/父回合级联）、`Shutdown`（宿主关闭）、`Crash`（重启后补记）；
  - 轮次结束只结束**前台**子代理的清理范围，运行任务属于后台任务，因此不受影响；这也解释了为什么 B5 必须把运行登记成任务，而不是挂在工具调用上；
  - 中止顺序固定：置运行"中止中"→ 取消脚本执行 → 经 `codeagent.agent.subagent` 服务逐个终止运行器代理表里的在途代理 → 经 worktree 服务收尾 → 落终态 → 由任务运行时发一次通知；收敛上限 30 秒、清理校验 5 秒按设计标注为"目标值，需实现配置化"；
  - 设计的三类取消场景（开始前/执行中/检查点）在上表里映射为 `User`/`Parent` 的子分类，写进运行快照，便于排障；重复取消幂等由运行任务状态机保证。
- **影响**：无对外变化；Workflow 只消费任务运行时与子代理服务的既有取消语义，不新增跨单元控制面。

### B11 发现、加载与内置模板

- **设计位置**：§F-WF-01（来源分级）、§F-WF-16（内置模板物化）。
- **外部承诺**：7 档来源、同名按档位确定性覆盖；内置模板可直接按名称使用，可被同名自定义脚本覆盖；脚本快照在受理时落盘。
- **内部设计**（自包含实现，不要求公共层新增资产种类）：
  - 插件清单的 `workflows/` 组件已支持声明（[manifest.rs](crates/core/plugins/tools-and-extensions/plugin-management/src/manifest.rs#L25)），但本仓没有加载器；Workflow 在自己的模块内实现"workflow 资产加载器"，通过 `codeagent.plugin.management` 服务读取组件清单（只消费已发布的服务，不 import 插件管理或 `extension-assets` 的实现），把 6 个插件档位映射到插件声明目录，`project`/`user` 两档映射到项目/用户目录，`bundled` 档由内置插件的 `workflows/` 组件提供；
  - 覆盖顺序按"低优先扫描、后扫覆盖先扫"实现，不依赖文件系统枚举顺序；目录 mtime 与内容哈希缓存由 Workflow 自己实现（与资产体系同构，但不共享代码，避免把"workflow 资产"变成公共层的新负担）；
  - 内置模板不再"物化到临时目录再当发现来源"，而是作为内置插件的 `workflows/` 组件存在（同一套加载器、同一套覆盖规则），这样"最低优先级、可被同名覆盖"自然成立，也省掉临时目录的生命周期问题；若坚持物化，则必须写明幂等、权限收紧与进程退出清理，且与组件模式二选一；
  - 名称校验沿用公共命名规则（1–128、字母数字与 `-`/`_`/`:`），由 Workflow 侧实现同一套校验；插件组件名另受 1–64 的更严约束。
- **影响**：无外部变化；无跨插件实现依赖（只经插件管理服务读取清单）。

### B12 脚本合同校验器与测试边界

- **设计位置**：§F-WF-02（静态合同校验）。
- **外部承诺**：错误码 + 逐条修复清单 + 最小正例；校验在派生之前完成且不执行脚本；即使不合规也落脚本快照。
- **内部设计**：校验器做成纯函数（源码 → 诊断列表），与沙箱执行分离，便于按仓库测试布局规则（`tests/` 与 `src/` 同级）单测；错误码表与修复清单作为静态数据，不散落在各检查分支；沙箱侧只消费"已通过校验的脚本"。
- **影响**：无外部变化；决定可测性与后续维护成本。

### B13 依赖审计（可机械校验）

- **设计位置**：§5.1.5（依赖假设）。
- **外部承诺**：不因装配方式改变任何对外行为。
- **内部设计**：
  - **允许的生产依赖清单**：Cordis SDK、`workflow-contracts`、各单元已发布的契约 crate（`subagent-contracts`、`task-jobs-contracts`、`context-management-contracts`、`permission-contracts` 等，只取 Service 槽与领域端口类型）、`core-runtime-services`、`core-wire`，以及公共层的非插件 crate（如 `crates/common/*`）；**禁止**出现 `codeagent-plugin-*` 依赖。
  - **服务槽清单**：以 §2.4 的表为准，逐个经 `ctx.get` 获取并做能力探测；缺席时按表中"降级"列在受理前拒绝，不得先受理再降级。
  - **反向检查**：其他单元不得 `use` Workflow 的类型；需要感知运行状态时只订阅事件（`task.*` 或 Workflow 内部事件）。
  - **结论**：本设计的全部跨单元交互都能落到 §2.4 的表里，**没有需要修改其他插件实现的条目**——B6 的可见性用工具目录既有能力（`NotVisible`）或每代理工具策略实现，B7 的 matcher 由 Workflow 自己发布，B11 的加载器自包含。
- **影响**：无；审计可自动化（依赖门禁脚本 + 服务槽断言）。

---

## 6. C 类：需要动外部面，本次不做（仅记录）

### C1 让 `POST /workflow/{workflowName}/run` 的响应带上 `runId` 与产物路径

- 诉求来自对 §F-WF-09 的字面解读。冻结响应只有 `{workflowName, status, input, session_id}`，要加字段就是改契约。
- 现状下功能不损失：运行标识可经 `task.started` 与工具结果获得（A2）。
- 结论：不改。

### C2 把"只读 + worktree"作为脚本可见的第四个隔离选项

- 需要给 `agent()` 的 `isolation` 增加取值，属扩外部面。
- 现状下三档已覆盖"只读巡检"与"副本内改写"两类需求；两者的叠加没有设计承诺。
- 结论：不改；若将来需要，另立变更并同步脚本契约文档。

---

## 7. 对设计文档的编辑清单

| 设计位置 | 改动类别 | 一句话 |
| --- | --- | --- |
| §5.1.1 第 2 段 | B1 | 明确 workflow 是 `execution_plans` 内的职责模块；依赖只经服务槽与自有契约 |
| 新增"服务与事件"小节 | §2.4 | 服务槽总表、缺席降级、事件口径 |
| §5.1.3.1 UC-WF-01 / UC-WF-07 | A2、A7 | 回执通道归位；取消场景映射 |
| §5.1.3.1 UC-WF-03 | B7 | 放行规则绑定内容哈希；`dontAsk`/`bypassPermissions` 行为 |
| §5.1.3.2 F-WF-01 | A3、B11 | 模板元数据口径；加载器与内置模板载体 |
| §5.1.3.2 F-WF-02 | B12 | 校验器形态与测试边界 |
| §5.1.3.2 F-WF-03 | A8、B3 | 外部选项→内部落点；depth 规则 |
| §5.1.3.2 F-WF-04 | A8、B3、B6 | 选项映射；`schema` 实现通道 |
| §5.1.3.2 F-WF-05 | B4 | 排队责任与门控上限关系 |
| §5.1.3.2 F-WF-06 | B2、B8 | 三档内部画像；只读降级；`wf_` 树 |
| §5.1.3.2 F-WF-07 | B6 | 结构化输出通道 |
| §5.1.3.2 F-WF-08 | B7 | 权限框架接入 |
| §5.1.3.2 F-WF-09 / F-WF-13 | A2、A4、A6 | 产物字段映射；状态词表 |
| §5.1.3.2 F-WF-10 | B5、B9、B10 | 进度预算来源；跨轮与取消 |
| §5.1.3.2 F-WF-11 | A6 | journal/snapshot 与契约字段 |
| §5.1.3.2 F-WF-12 | A6 | `cacheHits`/`resumeFromRunId` 语义 |
| §5.1.3.2 F-WF-14 / F-WF-15 | A7、B10 | 取消来源与清理顺序 |
| §5.1.3.2 F-WF-16 | A3、B11 | 内置模板 |
| §5.1.3.2 F-WF-18 | A1 | 鉴权与参数两列 |
| §5.1.3.2 F-WF-19 | A5 | 事件字段归属 |
| §5.1.3.3 | A4、B3、B4 | 状态机与排队/派发说明 |
| §5.1.5 | A9、B1、B13 | 依赖对象更名；依赖面收缩为服务槽与事件；依赖审计 |
| 子模块总览 §1.1 / §2.4 / §3 | A9 | 同步依赖与归属表述 |

---

## 8. 内部实现顺序建议

1. 接线（只经服务槽）：子代理、任务运行时、会话 worktree、权限、工具注册、HTTP 路由，逐个做能力探测与缺席拒绝，并固化装配配置快照；
2. 受理：运行任务登记（`LocalWorkflow`）、取消闭包、脚本快照与运行快照；
3. 发现与校验：加载器（6 档 + project/user）、静态合同校验器、模板元数据填充；
4. 执行：同步派发 + 准入队列 + 只读画像 + worktree 建/收 + `schema` 通道；
5. 产物与事件：journal 追加、进度聚合、终态回写、`task.*` 事件；
6. 控制动作：中止/跳过/重试；
7. 续跑：前缀匹配、复用计数、`resumeFromRunId`。

---

## 9. 验收口径（文档级）

- 冻结面零改动核对：7 个操作、DTO 字段、事件字段、工具入参、`isolation` 三档、用户可见行为逐项对照，全部保持原样；
- 设计文本新增内容只包含：映射表、内部实现说明、边界澄清，不含对外字段增删；
- 每处引用可溯源：仓库内文件用相对链接，契约仓用 crate + 符号；
- 解耦核对：生产依赖闭包里没有 `codeagent-plugin-*`；§2.4 的服务槽逐个可获取；其他单元不 `use` Workflow 类型；跨单元交互全部落在表中，无遗漏；
- 本评审不涉及源码与契约改动，交付物只有本文件。

---

## 10. 清理审查

- 本任务未产生临时脚本、测试输出、快照或备份；引用核验用的命令不落盘。
- 本文件为唯一新增产物；无被替代的旧文档，无需要恢复的证据。
- 设计仓（`CodeAgentDesign`）的落地按 §7 编辑清单单独进行，不在本次工作树内改动。
