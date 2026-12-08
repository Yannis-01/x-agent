# 3.1.6 详细设计 — Agent协同插件 · 子代理（Subagent）子模块

> **变更类型**：架构重构——Agent协同插件子代理子模块 Rust 设计，使用 Rust 语言开发
> **创建日期**：2026-11-24
> **关联文档**：需求规格 system_spec/内核/执行与调度/Agent协同/系统设计-内核-执行与调度-Agent协同-子代理.md、总体设计（详细设计-内核-执行与调度-Agent协同插件-总体设计.md）、完整版（详细设计-内核-执行与调度-ToolExecutor工具插件.md）
> **约束**：重构后保证当前已提供的子代理相关功能保持不变，对外暴露面与需求规格一致
> **文档定位**：本文档是 Agent协同插件子代理子模块的详细设计，覆盖子代理的定义层/派发层/执行层/结果与生命周期层；插件总体架构、ToolExecutor 工具插件、共享层见总体设计文档。

---

## 实现状态（2026-12-08）

> **已交付**：契约 crate 落在本仓 `crates/core/contracts/agent-coordination-contracts`（`subagent/{type,api}.rs`），
> 插件 crate 在 `crates/core/plugins/execution-and-scheduling/agent-coordination`；catalog/SSOT/边界/测试布局/workspace 门禁全绿，`coordination-smoke` 退出码 0。
> **未落地**项（REST/SSE/Task 集成/fork 真实执行/分屏/工作副本隔离/附件瀑布 Mapper/模型角色别名/跨重启续命）见实现设计 `docs/superpowers/specs/2026-12-07-agent-coordination-plugin-design.md` §3 非目标清单；本文其余章节保留设计原文，逐项状态以 §3.1.6.12 为准。

---

## 3.1.6.1 方案概述

> **架构标注**：任务运行时由 Task 插件（服务 `codeagent.execution.task`，未落地）提供，本子模块经 Cordis 服务注入消费
> `TaskRuntimePort` 的登记/状态/终止能力；工具注册与执行走 tool_runtime 插件（`ToolRuntimeService`），
> 子会话走 session / session-fork 插件，运行调度走 agent_runtime 插件。本子模块**不内联实现**
> 任务运行时、工具运行时或会话调度，只做子代理层的定义/派发/门控/结果/恢复。

### 1. 整体实现策略

子代理（Subagent）子模块是 Agent协同插件（`agent_coordination`）三子模块之一，负责回答"**谁在什么上下文中、用什么能力、以什么生命周期执行，以及结果如何回到父级**"。它是 Agent协同中最基础的执行单元：一次委托、独立上下文、结果回到父级。Agent Team 与 Workflow 均复用子代理作为执行底座——团队成员本身以"普通子代理"方式执行但拥有跨轮的团队身份；Workflow 通过 `agent()` 原语派生子代理会话。

整体实现策略：

1. **子模块形态**：作为 `crates/core/plugins/execution-and-scheduling/agent-coordination/` crate 内的
   `subagent/` 子模块存在（契约在本仓 `crates/core/contracts/agent-coordination-contracts` 的 `subagent` 模块，
   即 `subagent/type.rs` 与 `subagent/api.rs`；该 crate 与 team 同属 `agent_coordination` 一个逻辑插件）。
   **契约位置是对本设计的有意修订**：原稿写作"CodeAgentContracts 仓 `agent-coordination-contracts`"，
   实际交付落在本仓——外仓只能经默认分支 git 依赖引用，worktree 内无法编译验证。
   对外暴露 `Subagent` trait（8 个方法，见 §3.1.6.4 §2.2）与子代理领域数据结构；
   SDK HTTP API（2 个恢复接口）与 SSE 事件（5 类）**未落地**（见 §3.1.6.12）。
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
3. **模块边界**：子模块对外只暴露三块内容——`Subagent` trait 的 8 个方法（派发/终止/续命/恢复/查询）、子代理领域数据结构（`SubagentTask`/`DispatchInput`/`DispatchResult` 等）、以及服务槽 `AgentCoordinationService`（`codeagent.agent.coordination`）；内部定义解析/门控/执行/通知/恢复等实现细节不通过契约暴露。SDK HTTP API（2 个恢复接口）与 5 类 SSE 事件**未落地**（§3.1.6.12）。
4. **与任务运行时的交互（预留，A1）**：子模块通过 Cordis 服务注入 `TaskRuntimePort`，**当前为
   `DisabledTaskRuntime`（不实现后台能力）**。后台子代理在端口不可用时降级为同步；继承型 fork 在
   `fork_session` 之前拒绝（`BackgroundUnavailable`）。等 Task 插件落地后，
   替换 provider 即启用异步执行/通知/异步恢复，业务代码不改；TODO 见 §3.1.6.12。
   同步子代理不登记任务（跟随父回合，不独立生命周期）。

5. **与团队/workflow 的关系**：子代理是三者中最基础的执行单元，被 Agent Team 与 Workflow 复用为执行底座。团队成员本身以子代理方式执行但拥有跨轮团队身份（团队档案 + 消息箱）；Workflow 通过 `agent()` 原语派生子代理会话（每个子代理独立上下文 + 独立工具集 + 隔离档位）。三者之间没有身份互通、没有跨模块状态共享。
6. **隔离设计**：父会话级状态（子代理任务表、派发快照、并发计数器、恢复候选）按**父会话 ID** 隔离存入
   `HashMap<SessionId, ParentSessionState>`；每个子代理本身是一个独立子会话——普通子代理
   `create_session(session_id = agent_id(UUID), parent_session_id = 父会话)`，继承型 fork 用
   `fork_session(父 agent_id)` 返回的会话 ID 作为 `agent_id`；子会话由 SessionService/SessionForkService 持有，
   子代理模块不复制会话数据。项目级状态（代理定义缓存）按 `cwd` 隔离；进程级状态（配额常量、门控阈值、
   内置代理类型）全局只读。
7. **持久化**：子代理 = 子会话（普通子代理 `session_id = agent_id`，fork 用 `fork_session` 返回的会话 ID），
   转录由会话管理按既有格式写入；**不单独建任务输出文件**（输出=子会话转录）。恢复候选来自**进程内派发台账**
   （不是父会话转录、不是任务运行归档）；通知与事件依赖任务运行时，当前未落地。代理定义来自
   `subagent-management`（§2.7，已实现），不再是 mock。
8. **可靠性设计**：Rust 侧 panic 由运行时以 `JoinError → WorkerFaulted` 收敛，不用 `catch_unwind` 包裹业务；
事件发布失败仅日志记录、不阻塞主流程（fire-and-forget，当前事件发布为预留）；恢复逐个调用，单个失败不影响其余。

### 2. 实现要点

1. **功能等价迁移**：重构后保持需求规格中 F-SA-01~13,16 全部功能点行为不变——接口契约（2 个恢复接口）、SSE 事件（task.started/task.progress/task.notification/task.subagent_idle/message.part.delta 5 类）、状态机（待运行/运行中/已完成/失败/已终止五态）、优先级链（路由/定义来源/模型/隔离/同步后台/权限提示六链）、门控阈值（嵌套深度 5/会话并发 10/并行工具 10）等完全兼容。
2. **三形态执行**：**同步子代理**（父回合阻塞等待；已实现）、**后台子代理**（立即返回标识、完成通知回流；
   **预留**：任务运行时未实现前降级同步）、**继承型 fork**（继承父消息+系统提示、强制后台、仅交互式会话，
   判定见 §5.7；**预留**：任务运行时未实现前拒绝，且依赖 `fork_session` 落地）。三态由派发层按同步与后台
   优先级链决定。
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
   - **全局上限（C16）**：Runtime 另有全局 `max_instances`（默认 128）；`InstanceLimit/QueueFull` 映射为
     “子代理容量不足（可重试）”，不伪装成深度/并发超限。
   - **并发/嵌套计数归属（本轮到 Task 落地前）**：计数由派发层的 `DispatchGate` 自持——一张
     **每父会话**台账（运行中子代理数）加一张**每子代理深度**台账；不再由后台任务插件维护
     `reserve_slot/release_slot`。Task 插件落地后改用 `QuotaReservation` 在 `TaskRuntimePort::register` 内结算；
     `task.subagent_idle` 由 Task 在并发计数归零时发出，本模块不自行发射。
   - **并行工具调用上限**：不在本模块门控内。单次并行工具调用上限归 `ToolRuntimeService::execution_mode`
     与宿主调度；本模块不另设常量、也不排队。


4. **定义来源优先级（subagent-management 已落地）**：`Builtin > Plugin > Project > User`；同名定义按该顺序取
   最高一份，同一来源内按 provider `priority()` 降序、再按注册顺序裁决。文件来源只认 `.cac/agents` 下直接存放的
   `.md`（项目级 `<cwd>/.cac/agents`、用户级 `~/.cac/agents`），frontmatter 声明元信息、正文即系统提示；
   无名称/非法/超限/符号链接的文件跳过，不阻塞其它定义；`Plugin` 来源是本期预留的注册口。
5. **模型解析（C6，本轮三类取值 + effort）**：① `inherit` → 父 agent 的 `ModelRef`；② `provider/model`
   （如 `zhipu/glm5.4`）→ 按 `/` 拆分；③ 裸模型名（如 `glm5.4`，无 `/`）→ `ModelRef` 的 provider 为空，
   由模型服务在作用域内按唯一性解析；`effort` 映射到 `ModelRef.reasoning_effort`。
   解析发生在 `create_session` 之后、`run_agent` 之前；调用参数（显式 `ModelRef`）最高优先。
   **角色别名 `smallModel/mainModel/deepModel` 暂不支持**：本轮显式返回 `UnsupportedModelAlias`，
   不静默丢配置、也不回退 `inherit`（需要 `ModelSelector.resolve_role` 与 `SessionModelChoice → ModelRef`
   转换，见 §3.1.6.12）。多 owner 部署前再定 session 级解析或由宿主传递 owner。


6. **权限逐次判定（A5/C17）**：父级调 subagent 这一次由 Tool Runtime 的 guard/审批插件裁决；子代理运行中
   每次工具调用由 Loop 以 `(子代理 agent_id, 子会话 id)` 重新铸造 `TrustedCaller` 走同一条链，父级
   "已批准"不复用；后台无界面时 ask 绑定无应答方 → **拒绝**，不得默认放行。权限模式 6 档
   （default/acceptEdits/plan/auto/bypassPermissions/dontAsk）经 `create_session.permission_mode` 设到子会话；
   **继承规则**：定义 `permissionMode` > 父会话当前模式 > `default`，ask 不可用时不自动降级到 bypass。
7. **恢复与续命**：运行中续命（收消息继续，不新建任务）/ 停止后恢复（沿用原身份与上下文，**进程内台账缺失**返回 `SessionRecordMissing`、记录不是已停止状态返回 `Internal`）/ 批量恢复（子代理端口，台账候选识别→推荐/手动分类→逐个从中断点续跑）；恢复后形成新执行过程，再次终态按结果通知规则处理。**不存在** `AlreadyAbandoned`/`Expired` 这两个错误变体。
8. **通知去重与预算（预留，A1/A3）**：去重规则（一个任务一次终态最多一条通知、回退放弃/已同步返回不重复）
与预算规则（每轮 5 条/32000 字符、硬上限 200/160000）保留为需求；实现依赖任务运行时与事件发布，
当前不生效，落地时随 §2.1.1/§2.3 一并启用。

---

## 3.1.6.2 关键技术选型

### 1. 选型清单

| 组件/依赖名称 | 版本 | 类型 | 用途 | 引入原因 | 替代方案 | 许可证 | 备注 |
|---|---|---|---|---|---|---|---|
| tokio | 1.x | 开源库 | 异步运行时 | 子代理后台执行、续命阻塞等待、SSE 事件推送、超时控制、轮询定时器 | async-std / smol | MIT | 与 `native/Cargo.toml` workspace 依赖对齐 |
| serde / serde_json | 1.x | 开源库 | 序列化/反序列化 | 代理定义解析（.md frontmatter/.json）、会话记录读写、SDK HTTP API 入参出参、恢复候选序列化 | 手写 JSON 解析器 | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| anyhow | 1.x | 开源库 | 错误处理 | 子模块内部错误传播，对外错误用 `thiserror` 定义枚举 | thiserror-only / 手写 Error | MIT/Apache-2.0 | 内部用 anyhow，对外用 thiserror |
| thiserror | 2.x | 开源库 | 错误类型定义 | 定义 `AgentCoordinationError` 枚举的子代理相关变体，对外暴露结构化错误 | anyhow-only | MIT/Apache-2.0 | 对外错误必须结构化 |
| regex-lite | 0.1.8 | 开源库 | 正则匹配 | 代理定义解析（frontmatter 提取）、工具白/黑名单匹配、路径通配符 | regex（体积大）/ glob | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| dunce | 1.0 | 开源库 | 路径归一化 | 代理定义文件路径、输出文件路径、临时工作区路径 canonical 化，跨平台 | std::fs::canonicalize（Windows UNC 问题） | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| chrono | 0.4 | 开源库 | 时间戳 | 子代理任务起止时间、恢复候选时间、通知超时 | time / std::time | MIT/Apache-2.0 | 与 workspace 依赖对齐 |
| tracing | 0.1 | 开源库 | 日志追踪 | 子代理全链路 span（派发→执行→通知→恢复） | log / slog | MIT | 与 workspace 依赖对齐 |
| parking_lot | 0.12 | 开源库 | 同步原语 | RwLock/Mutex（会话级/项目级状态读写锁，比 std 更快无中毒） | std::sync::RwLock | MIT/Apache-2.0 | 读多写少场景优化 |
| 任务运行时端口（`TaskRuntimePort`，已接端口、provider 待落地） | - | 内部端口 | 任务运行时 | 后台/继承型子代理登记任务、进度/终态通知；当前 `DisabledTaskRuntime`（后台降级同步、fork 拒绝） | 子模块内联实现任务运行时 | 内部 | **端口已交付**，provider 等 Task 插件（`codeagent.execution.task`），见 §2.1.1 |
| 权限与审批（permission + authorization_and_approval） | - | 内部服务 | 权限决策 | 父级调用与子代理内部工具调用均由 Tool Runtime guard/审批链裁决；后台 ask 无应答即拒绝 | 直接调用权限模块 | 内部 | 子代理只提供身份与 `tool_policy`，见 §2.2 |
| 事件发布（预留） | - | 内部机制 | 事件发布 | `ctx.emit` + bootstrap `EventMapping`；当前 task.* 无发射/无映射（Noop） | tokio::broadcast / crossbeam | 内部 | 预留，见 §2.3 |
| SettingsProvider | - | 内部组件 | 配置持久化 | 代理定义文件路径解析、门控阈值读取 | 直接 readFileSync | 内部 | 依赖注入 |
| SessionService / SessionForkService | - | 内部服务 | 会话与会话分叉 | 普通子代理 `create_session(session_id=agent_id, parent_session_id)` 建子会话；继承型 `fork_session` 得子会话；open/close/delete/list_children | 直接调用 session 包 | 内部 | 依赖注入；子代理标识 = 子会话 ID（必须 UUID） |
| ToolRuntimeService | - | 内部服务 | 工具注册与执行 | `apply` 注册 `Agent` 工具定义（executor 内嵌）；调用经 prepare/invoke；guard/审批链由权限插件注册 | 直接调用 tools 包 | 内部 | 依赖注入；工具定义不含 checkPermissions |
| WorkspaceProvider | - | 内部组件 | 工作区/工作树 | 继承型子代理临时工作区创建与收尾 | 直接调用 git | 内部 | 依赖注入 |

### 2. 选型对比说明

#### 2.1 异步运行时选型对比

| 对比维度 | tokio | async-std | smol |
|---|---|---|---|
| 生态完善度 | 最完善 | 中 | 低 |
| 与 workspace 依赖一致 | 是（`native/Cargo.toml` 已用） | 否 | 否 |
| 后台任务 spawn | `tokio::spawn` | 有 | 有 |
| 续命阻塞等待 | `tokio::sync::oneshot` | 有 | 有 |
| 心跳/轮询定时器 | `tokio::time::interval` | 有 | 有 |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.2 错误处理方案对比

| 对比维度 | anyhow + thiserror 组合 | anyhow-only | thiserror-only |
|---|---|---|---|
| 内部错误传播 | anyhow 简化 `?` 传播 | 简化 | 需手动 From |
| 对外错误结构化 | thiserror 派生枚举 | 无结构 | 结构化 |
| SDK 错误码映射 | 枚举变体映射 HTTP 状态码 | 难 | 直接 |
| 结论 | **选用** | 不选用 | 不选用 |

#### 2.3 子代理执行形态对比：同步 vs 后台 vs 继承型 fork

| 对比维度 | 同步子代理 | 后台子代理 | 继承型 fork |
|---|---|---|---|
| 上下文来源 | 新上下文 + 系统提示 | 新上下文 + 系统提示 | 继承父消息 + 父系统提示 |
| 生命周期 | 跟随父回合，阻塞 | 独立任务，可跨回合 | 强制后台，可跨回合 |
| 任务登记（`TaskRuntimePort`） | 否（不独立生命周期） | 是（`register`） | 是（`register`） |
| 隔离 | 可选临时工作区 | 可选临时工作区 | 默认临时工作区 |
| 结果回传 | 直接作为工具结果返回 | 通知 + 输出文件 + 查询入口 | 通知 + 输出文件 |
| 父回合占用 | 是（一等到底） | 否（立即返回标识） | 否（强制后台） |
| 最大轮次 | 无特殊限制 | 无特殊限制 | 200 轮 |
| 适用场景 | 下一步依赖结果 | 长任务、可并行 | 需完整背景的再派发 |
| 主要代价 | 父回合被占用 | 结果延迟、需恢复机制 | 上下文成本高、必须隔离写 |
| 仅交互式会话 | 否 | 否 | 是 |
| 结论 | 三态并存，由派发层按优先级链决定 | 同左 | 同左 |

---

## 3.1.6.3 关键实现逻辑

> **当前实现状态（阅读本节前先看）**：同步子代理路径可用（`create_session → run_agent →
> wait_submission`）；**后台子代理是预留**（任务运行时未实现，当前降级同步）；**继承型 fork 是预留**
> （任务运行时未实现前拒绝启动，且 `fork_session` 本身仍是桩实现）。图 2/5.1/5.3 中的
> `TaskRuntimePort::register`、`task.notification` 步骤按"预留接线、未实现"理解；task.* 事件同样未发射、未映射（§2.3）。
> 深度口径、工具暴露、嵌套只能同步的规则见 §3.1.6.1 实现要点 2/3。


### 1. 核心流程图——子代理派发主流程（路由优先级 + 门控 + 三态分支）

> 本图描述的是 **Subagent::dispatch() 内部**的路由优先级 + 门控 + 三态分支逻辑。
> 入口是 Tool Runtime 的工具调用：agent-loop 的工具阶段执行 `prepare → invoke`，`invoke` 落到
> `Agent` 工具内嵌的 executor，executor 内部调 `Subagent::dispatch()`。执行层先建子会话
> （`create_session` 或 `fork_session`），再 `run_agent`。

```mermaid
flowchart TD
    A[工具阶段 prepare(Agent 工具调用)] --> B{显式继承型?}
    B -- 是 --> C[继承型 fork 路径]
    B -- 否 --> D{具名代理类型?}
    D -- 是 --> E[具名代理路径]
    D -- 否 --> F[通用代理兜底]
    E --> G{派发门控检查}
    F --> G
    C --> G2{继承型前置检查}
    G2 -- 非交互式会话 --> R1[拒绝 继承型仅交互式可用]
    G2 -- 在继承型子代理内部 --> R2[拒绝 不能再继承]
    G2 -- 通过 --> G
    G -- 嵌套深度>5 --> H[拒绝启动 返回当前深度与上限]
    G -- 会话并发>10 --> H2[拒绝启动 返回当前运行数与上限]
    G -- 通过 --> I{执行方式判定}
    I -- 继承型强制后台 --> J[后台执行]
    I -- 定义强制同步 --> K[同步执行]
    I -- 调用方要求后台且后台可用 --> J
    I -- 后台被整体禁用 --> K
    I -- 其他默认 --> J
    J --> L[派生 agent_id UUID]
    K --> L
    L --> M[create_session session_id=agent_id 或 fork_session]
    M --> N[run_agent session_id=子会话]
    N -- 后台 --> O[登记任务并立即返回 父级继续]
    N -- 同步 --> P[wait_submission 阻塞父工具调用]
    O --> Q[Loop 异步执行 每轮 task.progress]
    P --> R[RunReport 作为工具结果返回]
```

### 2. 核心流程图——后台子代理经 `TaskRuntimePort` 登记的全生命周期

```mermaid
flowchart TD
    A["Subagent::dispatch(run_mode=background)"] --> B[解析代理定义 装配模型/提示/工具能力/权限/隔离]
    B --> C[派生 agent_id UUID]
    C --> D[create_session session_id=agent_id parent_session_id=父会话]
    D --> E["TaskRuntimePort::register 登记任务"]
    E --> F["Task 侧分配编号 + 输出引用（output_ref）并置运行中"]
    F --> G[广播 task.started（Task 插件发射，未落地）]
    G --> H[run_agent 提交运行 立即返回回执]
    H --> I[父级继续工作 不阻塞]
    I --> J[Loop 在子会话上异步执行]
    J --> K{执行过程}
    K -- 每轮工具调用 --> L[publish task.progress]
    K -- 模型输出增量 --> L2[message.part.delta]
    L --> M{终态判定}
    L2 --> M
    M -- 正常结束 --> N1[status=completed 广播 task.notification 含摘要+输出位置]
    M -- 异常结束 --> N2[status=failed 广播 task.notification 含失败原因]
    M -- 用户终止 --> N3[abort(子会话)+terminate_task 广播 task.notification cancelled=true]
    M -- 父级回退放弃 --> N4[不投递完成通知 但仍关闭任务状态]
    N1 --> O[父级下一轮收到通知]
    N2 --> O
    N3 --> O
    O --> P{父级是否处理过?}
    P -- 调用过工具/用户发消息 --> Q[status=manual_retry]
    P -- 仅限流/系统唤醒/无后续 --> R[status=recommended_retry]
    P -- 父级从未得知 --> R
    Q --> S[加入恢复候选]
    R --> S
```

### 3. 核心流程图——继承型 fork 子代理流程

```mermaid
flowchart TD
    A[调用方显式选择继承型] --> B{前置检查}
    B -- 非交互式会话 --> R1[拒绝 继承型不可用]
    B -- 在继承型子代理内部 --> R2[拒绝 不能再继承 避免无限套娃]
    B -- 通过 --> C[fork_session 父 agent 的会话]
    C --> D{fork 成功?}
    D -- 否 源会话/转录不可用 --> R3[任务失败 说明原因 不回退主工作区]
    D -- 是 --> E[新会话 ID 即 fork 子代理 agent_id]
    E --> F[登记任务 TaskRuntimePort::register]
    F --> G[run_agent 强制后台 轮次上限见 §11.2.8]
    G --> H[不加载代理说明文件和版本库状态]
    H --> I[Loop 在 fork 子会话上执行 工具经 Tool Runtime]
    I --> J{终态}
    J -- 完成/失败/终止 --> K{派发参数要求隔离?}
    K -- 是 --> L[按会话工作区策略处理 失败不回退]
    K -- 否 --> M[子会话保留 供恢复/审计]
    L --> N[通过通知返回结果与子会话信息]
    M --> N
    N --> O[父级决定后续处理 含是否合并隔离区变更]
```

### 4. 核心流程图——中断后批量恢复流程

```mermaid
flowchart TD
    A[用户/调用方发起恢复查询] --> B[读进程内派发台账 该父会话的记录]
    B --> C{记录状态是 Failed?}
    C -- 否（含 Terminated / Completed / Running） --> F[不列入候选]
    C -- 是 --> D{error_type 属于已知失败类型?}
    D -- 否 --> F
    D -- 是 rate_limit / api_error / no_response_requested --> E[列入候选]
    E --> H{同父会话此后已有成功终态?}
    H -- 是 --> K[status=manual_retry]
    H -- 否 --> L[status=recommended_retry]
    K --> M[候选数组返回 含 agentId/errorType/status/summary]
    L --> M
    M --> N{用户选择 agentIds?}
    N -- 未选择 --> O[空操作]
    N -- 含不在候选的 ID --> P[进入 rejectedAgentIds 其余照常]
    N -- 选择若干 --> Q[逐个 run_agent 续跑（台账里 Terminated 的记录也可续命）]
    P --> Q
    Q --> R[单个失败不影响其余]
    R --> S[返回 attempts + rejectedAgentIds]
```

### 5.1 核心时序图——后台子代理派发→执行→通知→父级收到

> **调用链说明（v2 修订）**：子代理作为工具注册到 Tool Runtime。agent-loop 的工具阶段由 Loop 统一
> `prepare → execution_mode → invoke`；`invoke` 落到 `Agent` 工具内嵌的 executor，executor 内部调
> `Subagent::dispatch()`。`dispatch()` 内依次调五层内部 trait（Definition→Dispatch→Execution→Result；
> 续命/恢复走 Recovery），执行层先建子会话再 `run_agent`。同步/后台/继承型三态共用这条链，
> 只在“是否等待 `wait_submission`、是否登记任务、用 `create_session` 还是 `fork_session`”上分叉。

```mermaid
sequenceDiagram
    participant AL as 主代理(agent-loop)
    participant TRT as ToolRuntimeService
    participant SG as SubagentCoordinator（对外 Subagent trait）
    participant DF as DefinitionLayer（内部 定义层）
    participant DP as DispatchLayer（内部 派发层）
    participant EX as ExecutionLayer（内部 执行层）
    participant SS as SessionService
    participant AR as AgentRuntime
    participant TR as Task 插件（`TaskRuntimePort`）
    participant EV as 事件发布(ctx.emit)

    AL->>TRT: prepare(ToolCall{name:"Agent", run_mode=background})
    TRT->>TRT: guard/审批 + 参数校验
    TRT->>SG: invoke → 工具 executor → Subagent::dispatch()

    rect rgb(240, 248, 255)
        Note over SG: Subagent::dispatch() 内部依次调用五层 trait
        SG->>DF: resolve_definition(agent_type, active_agents)
        DF-->>SG: AgentDefinition(model, tools, permissionMode, ...)
        SG->>DP: route_and_gate(input, definition, parent_session_id)
        DP->>DP: 路由优先级+门控检查（嵌套深度5/会话并发10）
        DP->>DP: MCP 依赖检查 / 系统提示装配 / 工具池组装
        DP-->>SG: DispatchPlan(形态/模型/工具能力/权限/隔离)
        SG->>SG: 派生 agent_id（UUID）
        SG->>SS: create_session({session_id=agent_id, parent_session_id, ...})
        SS-->>SG: SessionHandle
        SG->>EX: execute(plan, session=子会话) 后台形态
        EX->>TR: register(TaskRegistration{agent_id, child_session_id}) → TaskHandle
        TR->>TR: 分配编号+创建输出文件+状态置运行中
        TR->>EB: publish task.started
        EX->>AR: run_agent(RunAgentRequest{session_id=子会话, prompt, agent_options})
        AR-->>EX: RunAgentReceipt{submission_id, disposition}
        EX-->>SG: BackgroundResult（agent_id + task_id + output_path）
        SG->>SG: 并发计数登记（终态时递减）
    end

    SG-->>TRT: BackgroundResult
    TRT-->>AL: 工具结果返回（父级立即继续工作）

    Note over AR: Loop 在子会话上驱动模型-工具循环
    loop 执行轮次
        AR->>TRT: prepare/invoke(tool, input)（TrustedCaller=子代理身份）
        TRT-->>AR: 工具结果
        EX->>TR: publish_progress
        TR->>EB: publish task.progress
    end

    alt 正常完成 / 异常结束
        AR-->>SG: SubmissionReport（Executed(RunReport)）
        SG->>TR: 状态置终态 → publish task.notification（status=completed/failed）
        TR->>EB: publish task.notification（摘要+输出位置）
        EB-->>AL: 父级下一轮收到通知
    else 用户终止
        AL->>TRT: prepare/invoke(interrupt 工具)
        TRT->>SG: terminate(agent_id)
        SG->>AR: abort(子会话)
        SG->>TR: terminate_task(task_id, is_user_initiated=true) → task.notification（cancelled=true）
    end
    SG->>SG: 递减并发计数；子会话按策略保留（供恢复）或 close
```

**关键点描述**：

1. **调用链：agent-loop → Tool Runtime → `Agent` 工具执行体 → `Subagent::dispatch` → 五层 trait**：
   agent-loop 的工具阶段由 Loop 执行 `prepare → execution_mode → invoke`；`invoke` 落到 `Agent` 工具
   定义自带的执行体（`ToolDefinition.executor`），执行体内部调 `Subagent::dispatch()`。子代理不实现管线，也不实现工具自检。
2. **对外接口与内部五层的调用顺序**（`Subagent::dispatch()` 内部）：
   - **DefinitionLayer**：`resolve_definition` 调 `SubagentCatalogService.get(agent_type)` 取定义（§2.7）；
   - **DispatchLayer**：`route_and_gate` 做路由/门控/MCP 依赖/系统提示装配/工具池组装，返回 DispatchPlan；
   - **ExecutionLayer**：`execute` 按形态执行——先 `create_session`/`fork_session` 得到子会话，
     再 `run_agent`；后台/继承型登记任务，同步不登记；
   - **ResultLayer**：`notify_terminal` 登记终态、去重通知、控制通知预算。
3. **子会话是执行前提**：`AgentRuntimeService` 以 `session_id` 为调度键，因此必须先有子会话；
   普通子代理 `session_id = agent_id`，继承型 fork 用 `fork_session` 返回的会话 ID 作为 agent_id。
4. **派发即返回**：后台形态 `run_agent` 受理后立即返回 `RunAgentReceipt`（`Started`/`Queued`），
   父级不阻塞；子代理异步执行。
5. **事件驱动通知**：task.started → task.progress → task.notification（终态，携带摘要+输出位置）；
   事件经 `ctx.emit` 发布、由 bootstrap `EventMapping` 映射为 SSE，fire-and-forget，不阻塞子代理执行。
6. **权限逐次判定**：子代理每轮工具调用经 Tool Runtime 的 guard/审批链；后台子代理无弹窗走自动决策，
   无决定则拒绝；拒绝只影响当前调用，不终止整个任务。
7. **终态收敛**：`RunReport.outcome`（`Completed/Stopped/Interrupted/Failed`）映射到通知的
   `completed/failed/stopped`；用户终止额外带 `cancelled=true`。
8. **父级下一轮收到通知**：task.notification 进入父级下一轮，父级先看状态与摘要，再决定是否读取完整输出。

### 5.2 核心时序图——同步子代理派发→执行→结果返回父级

> **同步子代理特点**（对比后台）：跟随父工具调用阻塞等待，**不登记任务**（不独立生命周期），
> 无 task.started/task.notification，结果直接作为工具结果返回。实现为
> `create_session → run_agent → wait_submission`；工具调用经 Tool Runtime 的 `prepare/invoke`。

```mermaid
sequenceDiagram
    participant AL as 主代理(agent-loop)
    participant TRT as ToolRuntimeService
    participant SG as SubagentCoordinator（对外 Subagent trait）
    participant DF as DefinitionLayer（内部 定义层）
    participant DP as DispatchLayer（内部 派发层）
    participant EX as ExecutionLayer（内部 执行层）
    participant SS as SessionService
    participant AR as AgentRuntime

    AL->>TRT: prepare(ToolCall{name:"Agent", run_mode=sync})
    TRT->>TRT: guard/审批 + 参数校验
    TRT->>SG: invoke → 工具 executor → Subagent::dispatch()

    rect rgb(240, 248, 255)
        SG->>DF: resolve_definition(agent_type, active_agents)
        DF-->>SG: AgentDefinition(model, tools, permissionMode, ...)
        SG->>DP: route_and_gate(input, definition, parent_session_id)
        DP->>DP: 路由优先级 + 门控检查（嵌套深度5/会话并发10）
        DP->>DP: MCP 依赖检查 / 系统提示装配 / 工具池组装
        DP-->>SG: DispatchPlan(形态=Sync/模型/工具能力/权限/隔离)
        SG->>SG: 派生 agent_id（UUID）
        SG->>SS: create_session({session_id=agent_id, parent_session_id, cwd, agent, permission_mode})
        SS-->>SG: SessionHandle
        Note over SG: 同步形态：不调 TaskRuntimePort::register，不创建输出文件
    end

    SG->>AR: run_agent(RunAgentRequest{session_id=agent_id, prompt, agent_options})
    AR-->>SG: RunAgentReceipt{submission_id, disposition=Started{run_id}}
    Note over SG,AR: 父工具调用阻塞等待
    SG->>AR: wait_submission(session_id, submission_id)
    AR-->>SG: SubmissionReport → RunReport（reply/usage/turn_count/outcome）

    loop 执行轮次（由 Loop 驱动，不在子代理内）
        AR->>TRT: prepare/invoke(tool, input)（TrustedCaller=子代理身份）
        TRT-->>AR: 工具结果
    end

    SG-->>TRT: RunReport
    TRT-->>AL: 工具结果返回（父回合继续，结果直接可用）
```

**同步形态关键点**：

1. **不登记任务**：同步子代理跟随父回合，不调 `TaskRuntimePort::register`，不创建输出文件，不独立生命周期。
2. **先建子会话**：`create_session(session_id=agent_id, parent_session_id)`；再 `run_agent`，
   最后 `wait_submission` 取 `SubmissionReport → RunReport`。
3. **父回合阻塞**：父工具调用等待 `RunReport`，结果直接可用（下一步依赖结果的场景）。
4. **超时提示转后台**：提示由 UI 层实现（界面支持才提示，不强制切换）；后台被整体禁用时一律同步。
5. **调用链与后台一致**：同样经 Tool Runtime 的 `prepare/invoke`，内部同样调五层 trait，
   区别只在 ExecutionLayer 的形态分支（`wait_submission` vs 立即返回）。

### 5.3 核心时序图——继承型 fork 子代理派发→执行→通知→子会话与可选隔离处理

> **继承型 fork 特点**（对比后台）：用 `fork_session` 从父 agent 的会话复制消息链得到子会话，
> **强制后台**（轮次上限见 §11.2.8 备注）、仅交互式会话可用、不能再继承；不走侧链文件，也不再
> “复制父消息+系统提示”由子代理自己实现。调用链与后台一致，区别在 ExecutionLayer 的
> `execute_inherited` 形态 + `SessionForkService`。

```mermaid
sequenceDiagram
    participant AL as 主代理(agent-loop)
    participant TRT as ToolRuntimeService
    participant SG as SubagentCoordinator（对外 Subagent trait）
    participant DF as DefinitionLayer（内部 定义层）
    participant DP as DispatchLayer（内部 派发层）
    participant EX as ExecutionLayer（内部 执行层）
    participant SS as SessionForkService
    participant TR as Task 插件（`TaskRuntimePort`）
    participant EV as 事件发布(ctx.emit)
    participant AR as AgentRuntime

    AL->>TRT: prepare(ToolCall{name:"Agent", inherit=true})
    TRT->>TRT: guard/审批 + 参数校验
    TRT->>SG: invoke → 工具 executor → Subagent::dispatch()

    rect rgb(240, 248, 255)
        SG->>DF: resolve_definition(agent_type, active_agents)
        DF-->>SG: AgentDefinition（继承型：复制父消息+父系统提示）
        SG->>DP: route_and_gate(input, definition, parent_session_id)
        DP->>DP: 前置检查：非交互式拒绝 / 继承型内部再继承拒绝
        DP->>DP: 路由优先级+门控检查(嵌套深度5/会话并发10)
        DP-->>SG: DispatchPlan(形态=InheritFork/继承父模型/强制后台)
        SG->>EX: execute(plan, parent_session_id) 继承型形态
        EX->>SS: fork_session(父 agent_id, None, None, None)
        alt fork 成功
            SS-->>EX: 子会话 ID（= fork 子代理 agent_id）
        else 源会话/转录不可用
            SS-->>EX: ForkError（SessionNotFound/InvalidInput/Persistence）
            EX->>SG: 失败结果（说明原因）
        end
        EX->>TR: register(TaskRegistration{agent_id=子会话ID}) → TaskHandle
        TR->>EB: publish task.started
        EX->>AR: run_agent(RunAgentRequest{session_id=子会话, agent_options{agent_id=子会话, parent_agent_id=父}})
        AR-->>EX: RunAgentReceipt（不等待）
        EX-->>SG: InheritedResult（agent_id + task_id）
        SG->>SG: 并发计数 登记
    end

    SG-->>TRT: InheritedResult
    TRT-->>AL: 工具结果返回（父级立即继续工作）

    Note over AR: 强制后台；Loop 在子会话上驱动模型-工具循环（轮次上限见 §11.2.8 备注）
    loop 执行轮次
        AR->>TRT: prepare/invoke(tool, input)（TrustedCaller=子代理身份）
        TRT-->>AR: 工具结果
        EX->>TR: publish_progress
        TR->>EB: publish task.progress
    end

    AR-->>SG: 终态（SubmissionReport/RunReport）
    SG->>TR: 状态置终态 → publish task.notification
    TR->>EB: publish task.notification（结果 + 子会话/工作区信息）
    EB-->>AL: 父级下一轮收到通知
    SG->>SS: （收尾）子会话保留，按策略 close/delete
    Note over AL: 父级决定是否合并隔离区变更
```

**继承型 fork 关键点**：

1. **继承父上下文**：`fork_session(父 agent_id, at_anchor=None, full=None)` 复制父会话可达消息并重写身份，
   子代理起点即 fork 出的消息链；不加载代理说明文件和版本库状态。
2. **前置检查**（DispatchLayer.route_and_gate）：非交互式会话拒绝、继承型子代理内部再继承拒绝。
3. **强制后台**：继承型一律后台；轮次上限属于 Loop 预算（`LoopLimits.max_turns`），当前 Runtime 接口
   无法按 Run 注入，需 agent-runtime 扩展或按 `loop-stage` 事件计数后 `abort`（弱约束，见 §11.2.8）。
4. **隔离可选**：fork 本身不改工作区；只有派发参数要求隔离时才经会话工作区能力创建，失败则任务失败、
   不回退主工作区。
5. **标识来源**：fork 返回的新会话 ID 就是 fork 子代理的 `agent_id`（不再另行生成）；
   `AgentOptions.agent_id = 新会话 ID`、`parent_agent_id = 父 agent id`。
6. **调用链差异**：与后台一致（`create_session` 换成 `fork_session`），其余仍为 `run_agent` + 任务登记 +
   通知；工具调用经 Tool Runtime 的 `prepare/invoke`。

### 6. 核心时序图——续命：运行中收消息继续 vs 停止后恢复

> **路由优先级**：运行中 > 已停止 > 有记录（仅靠子会话转录恢复）。三者都对应同一个子会话
> `session_id = agentId`，区别只在是否已有活动 Run、实例是否已被 dispose。
> **恢复范围：只处理异步子代理**；同步子代理跟随父回合、fork 子代理随父会话，二者都不做恢复
> （teammate 成员的恢复路由属团队文档）。


```mermaid
sequenceDiagram
    participant AL as 主代理
    participant SG as SubagentCoordinator
    participant RT as 路由层
    participant SS as SessionService
    participant AR as AgentRuntime

    Note over AL,SG: 场景1：运行中续命（路由命中 运行中）
    AL->>SG: send_message(agent_id, message)
    SG->>RT: 路由收件人（运行中 > 已停止 > 有记录）
    RT-->>SG: 目标仍在运行
    SG->>AR: run_agent(同一子会话, 相同 AgentOptions)
    AR-->>SG: Queued{position}（活动 Run 结束后执行）
    SG-->>AL: 已入队 不新建任务

    Note over AL,SG: 场景2：停止后恢复（路由命中 已停止，子会话仍存在）
    AL->>SG: send_message(agent_id, message)
    SG->>RT: 路由收件人
    RT-->>SG: 目标已停止 但有子会话
    SG->>SS: open_session(agent_id)
    alt 子会话存在且台账里记录是可恢复的终态
        SS-->>SG: SessionHandle
        SG->>AR: run_agent(子会话, 复用 AgentOptions 快照)
        AR-->>SG: RunAgentReceipt
        SG-->>AL: 恢复成功 走正常通知路径
    else 校验失败
        SG-->>AL: 拒绝恢复 说明原因（SessionRecordMissing / Internal）
    end

    Note over AL,SG: 场景3：实例已驱逐 → 直接重建运行
    AL->>SG: send_message(agent_id, message)
    SG->>RT: 路由收件人
    RT-->>SG: 实例已 dispose 但子会话与转录仍在
    SG->>SS: open_session(agent_id) 校验转录可读
    alt 可重建
        SS-->>SG: SessionHandle
        SG->>AR: run_agent(子会话, 复用 AgentOptions 快照)
        AR-->>SG: RunAgentReceipt（Runtime 重建实例）
        SG-->>AL: 恢复成功
    else 不可重建
        SG-->>AL: 拒绝恢复 说明原因（转录缺失 / SessionRecordMissing / Internal）
    end
```

#### 6.1 恢复重建子时序图（场景2/3 共用的上下文重建过程）

> **架构级决策点（v2 修订）**：只恢复**异步子代理**；恢复以“子会话”为唯一上下文来源，
> `open_session(agentId)` 校验子会话后读取转录重建。上下文过滤（未完成工具调用/孤立思考/空白）由
> agent_runtime 的上下文装配负责，子代理只做“已放弃/已过期/任务归属”的业务校验；恢复的执行形态是
> `run_agent`（需要同步结果时再加 `wait_submission`），不再有 `register_foreground`，任务登记统一走 `TaskRuntimePort::register`
> 两套恢复注册。


```mermaid
sequenceDiagram
    participant SG as SubagentCoordinator
    participant SS as SessionService
    participant ST as TranscriptService
    participant AR as AgentRuntime
    participant MD as 父会话通知记录

    Note over SG: 恢复入口：按 agentId 定位子会话与任务
    SG->>MD: 读取失败通知（agentType / errorType / 终态时间）
    alt 异步子代理（子会话存在）
        SG->>SS: open_session(agentId)
        SS-->>SG: SessionHandle（parent_session_id 校验）
        SG->>ST: 读取子会话消息视图 / 转录
        ST-->>SG: 历史消息序列
        SG->>SG: 业务级校验：未完成工具调用/空白由装配层处理；校验已放弃/已过期
    else 子会话已删除/转录缺失
        SG-->>SG: 拒绝恢复（SessionRecordMissing）
    end


    SG->>SG: 追加续接提示（createUserMessage(续接 prompt)）

    alt 同步恢复（后台不可用）
        SG->>AR: run_agent(RunAgentRequest{session_id=子会话, prompt, agent_options})
        SG->>AR: wait_submission(session_id, submission_id)
        AR-->>SG: SubmissionReport → RunReport（供工具结果返回）
    else 异步恢复
        SG->>AR: run_agent(同上)
        AR-->>SG: RunAgentReceipt（不等待）
        Note over SG: 终态通知后置（任务运行时，TODO）
    end
```

#### 6.2 恢复重建关键点

1. **单源为主**：只恢复异步子代理；上下文以子会话转录 + 父会话失败通知为准，不再有 sidecar 双源。

2. **过滤由上下文装配承担**：未完成工具调用、孤立思考、空白内容由 agent_runtime 的上下文装配
   （`remove_incomplete_tools` 等）处理；子代理只在“续接提示”前做业务级校验（任务是否已放弃/过期）。
3. **worktree 可选**：只有派发时要求隔离才涉及会话工作区；不存在“fork 强制临时工作区”的要求，
   也不依赖 mtime 刷新（当前工作区能力见 §11.2.6）。
4. **定义还原**：按通知记录里的 `agentType` 还原定义；定义缺失或已变更时降级通用代理，并保持
   `parent_agent_id`/`agent_name` 不变，避免复用比较失败（`AgentOptionsConflict`）。

5. **同步/异步返回形态**：后台被禁用时同步恢复（`run_agent` + `wait_submission`，结果回 `RunReport`）；
   异步恢复 `run_agent` 后立即返回，终态走通知路径。
6. **路由与场景对应（仅异步子代理）**：场景1 命中“运行中”（Runtime 队列受理，不再新建）；
   场景2 命中“已停止”（`open_session` 子会话后 `run_agent`）；场景3 命中“有记录”（实例已 dispose，
   直接 `run_agent`，Runtime 重建实例）。同步子代理与 fork 子代理不参与恢复；teammate 成员的恢复路由属
   团队文档，不在子代理 §6。


### 7. 异常场景设计

| 异常类别 | 异常描述 | 异常处理机制 |
|---|---|---|
| 系统错误 | 代理定义文件读取失败（权限不足/文件损坏） | 跳过该候选继续尝试下一来源，不直接报错；所有来源均不可用则降级通用代理 |
| 系统错误 | 临时工作区创建失败（磁盘满/路径无效） | 继承型子代理任务失败并说明原因，不回退主工作区；Rust 侧返回 `AgentCoordinationError::Internal`（无专用变体）。**本轮隔离未落地**，继承型不建 worktree，因此这条路径当前不可达 |
| 系统错误 | Rust 侧 panic（unwrap None / 数组越界） | worker 边界收敛为 `AgentError::WorkerFaulted` / `InstanceFaulted`，子代理按失败终态处理；不使用 `catch_unwind` |
| 系统错误 | 事件发布失败（`ctx.emit` / SSE 映射） | 日志记录错误后继续，不阻塞主流程（fire-and-forget） |
| 系统错误 | 会话记录读写失败（恢复时） | 拒绝恢复并说明原因（会话记录缺失） |
| 系统错误 | LlmProvider 调用失败（限流/服务端错误） | 作为可恢复候选，任务标记失败，等待用户恢复 |
| 用户输入错误 | 创建子代理时任务描述/说明缺失 | 校验拒绝，返回 `AgentCoordinationError::MissingField`，SDK 返回 400，一次列出缺失项 |
| 用户输入错误 | 指定的代理类型不存在 | 拒绝创建并列出可用类型，返回 `AgentCoordinationError::AgentTypeNotFound` |
| 用户输入错误 | 收件人格式非法（非纯名字或标识） | 拒绝，要求使用纯名字或标识 |
| 用户输入错误 | 恢复时选择不在候选中的编号 | 拒绝并回显 |
| 业务逻辑错误 | 嵌套深度超限（>5 层） | 拒绝启动，返回当前深度与上限，不创建任务 |
| 业务逻辑错误 | 会话并发超限（>10） | 拒绝启动，返回当前运行数与上限，提示等待已有子代理完成或调高上限 |
| 业务逻辑错误 | 继承型在非交互式会话使用 | 拒绝，继承型仅交互式会话可用 |
| 业务逻辑错误 | 继承型子代理内部再次继承 | 拒绝，避免无限套娃 |
| 业务逻辑错误 | 恢复候选不满足"同任务后续无成功通知" | 跳过该候选而非报错 |
| 业务逻辑错误 | 后台被整体禁用（`CODEAGENT3_DISABLE_BACKGROUND_TASKS`） | 后台不可用，一律同步；不提示转后台，不执行自动后台 |
| 业务逻辑错误 | 重复终态通知 | 同一任务只接受第一个终态，重复完成/失败不重复通知 |
| 安全类异常 | 后台子代理无界面请求权限询问 | 不可弹窗；走自动决策钩子，无决定则拒绝，不得默认放行 | **恢复**：拒绝后任务标记"权限被拒"，父级收到拒绝原因可重试或终止；无自动放行路径 |
| 安全类异常 | 子代理输出文件跟随任意快捷方式 | 读取入口限定在会话输出目录，不跟随无关快捷方式 | **终止**：发现跟随快捷方式时拒绝本次读取（返回读取失败），记 WARN 日志；不终止任务，仅跳过本次读取 |
| 安全类异常 | 完成通知内容伪造 | 通知内容必须做转义，防止子代理输出伪造通知结构 | **恢复**：转义失败→丢弃本次通知 + 记 ERROR 日志 + 任务标记可疑（终态通知标记"内容转义失败"），父级可查询任务状态感知 |
| 安全类异常 | 终止操作跨会话/跨父级误杀 | 终止必须校验任务归属 | **终止**：校验失败时拒绝终止操作（返回 `AgentCoordinationError::NotOwner`），任务不受影响继续运行 |
| 安全类异常 | 隔离区清理删除有未提交变更的目录 | 有变更时保留并返回路径，不删除 | **恢复**：保留工作区并返回路径与分支信息，提示父级合并；无变更则清理 |
| 系统负载 | 多 session 并发子代理派发堆积 | 会话并发上限 10 + 嵌套深度 5，门控检查在派发前完成 |
| 系统负载 | 通知过多淹没父级 | 每轮通知预算 5 条/32000 字符，超出推迟到下一轮；硬上限 200 条/160000 字符 |
| 系统负载 | 大输出拖垮上下文 | 单次通知结果约 8000 字符（上限 32000）；输出读取走子会话转录，由会话/转录服务的读取限额约束；**不单独建输出文件**（C7） |

---

## 3.1.6.4 类或组件设计

> **cloudmodeling 类图说明**：Rust trait/struct 不适用 UML 类图，本节用文本结构树（模块结构树）+ Rust trait/struct 代码块替代 UML 类图。`SubagentCoordinator`/`SubagentPorts` 聚合结构 + 五层内部 trait + 上游 trait 关系见 §2.1「聚合结构（契约服务槽 + 插件侧协调器）」与 §2.2 `Subagent` trait 代码块。

### 1. subagent 子模块结构树

```text
crates/core/contracts/agent-coordination-contracts/         # 本仓契约 crate（裁决 3：原稿写"外仓"，已修订）
├── Cargo.toml                  # name = agent-coordination-contracts
└── src/
    ├── lib.rs                  # 模块声明与根级重导出
    ├── services.rs             # AgentCoordinationService（Service::NAME = "codeagent.agent.coordination"）
    ├── error.rs                # AgentCoordinationError：32 个变体 + 稳定 code()
    ├── ports.rs                # TaskRuntimePort + 任务值类型（TaskId/TaskHandle/TaskRegistration/
    │                           # TaskProgress/TaskTerminalResult/TaskSnapshot/TaskError/QuotaReservation/
    │                           # CancelOrigin/OutputRef）
    ├── approval.rs             # ApprovalReplyPort + ApprovalChoice/ApprovalReplyError/UnavailableApprovalReply
    ├── subagent/
    │   ├── mod.rs
    │   ├── type.rs             # DispatchInput/DispatchResult/SyncResult/BackgroundResult/InheritedResult/
    │   │                       # SubagentTask/SubagentResult/SubagentStatus/SubagentForm/RecoveryCandidate/
    │   │                       # RecoveryAttempt/RecoveryPipelineResult 等
    │   └── api.rs              # Subagent trait（8 个方法，全部 BoxFuture）
    └── team/                   # 团队契约（见团队文档）
        ├── mod.rs
        ├── type.rs
        └── api.rs

crates/core/plugins/execution-and-scheduling/agent-coordination/
├── Cargo.toml                  # package.metadata.codeagent：domain=execution-and-scheduling, plugin_id=agent_coordination
├── src/plugin.rs               # Cordis 入口：inject 声明七个必需 + 可选服务；apply 顺序注册工具/发布服务槽/注册静态段，
│                               # 并登记一个有序 defer（注销工具 → drain_registration → 成员台账 drain → 注销静态段）
├── src/plugin/factory.rs       # Factory / Activation
├── src/config.rs               # AgentCoordinationConfig（teams_root）+ GateSettings（门控阈值与环境变量）
├── src/error.rs                # 上游错误 → AgentCoordinationError 的映射
├── src/context.rs              # 可信调用方视图（CallerView）
├── src/descriptor.rs           # PLUGIN_ID / DESCRIPTOR（catalog 反查）
├── src/ports/
│   ├── mod.rs
│   └── task_runtime.rs         # DisabledTaskRuntime：Task 落地前的任务运行时桩（恒不可用）
├── src/tools/                  # 四个工具定义与执行体
│   ├── mod.rs
│   ├── agent_tool.rs           # Agent：普通派发 + 团队派生（团队开关关闭时该分支固定 feature_disabled）
│   ├── team_tools.rs           # TeamCreate（Exclusive 执行模式）/ TeamDelete
│   └── message_tool.rs         # SendMessage
├── src/subagent/
│   ├── mod.rs                  # 五层内部 trait 组合 + SubagentCoordinator（持 SubagentPorts，按 plan.form 选执行实现）
│   ├── types.rs                # 内部类型：DispatchPlan / SubagentPorts / 台账记录
│   ├── definition.rs           # 定义层（catalog.get + mode/工具/深度/MCP 校验）
│   ├── dispatch.rs             # 派发层（路由/模型/隔离/同步后台优先级 + 门控）
│   ├── execute_sync.rs         # SubagentExecution 实现之一：同步（create_session → run_agent → wait_submission）
│   ├── execute_background.rs   # SubagentExecution 实现之二：后台（create_session → TaskRuntimePort::register → run_agent，立即返回）
│   ├── execute_inherited.rs    # SubagentExecution 实现之三：继承型 fork（fork_session → run_agent，强制后台）
│   ├── gating.rs               # DispatchGate：每父会话并发台账 + 每子代理深度台账（裁决 8）
│   ├── result.rs               # 结果台账（去重/归属路由/空值标记/截断/批量等待）
│   └── recovery.rs             # 续命与恢复（open_session/run_agent；候选来自进程内派发台账）
├── src/team/                   # 团队六层与编排（archive/mailbox/identity/location/lifecycle/approval、
│                               # members/membership 指针/liveness/shutdown/recovery/attachments）；详见团队文档
├── src/bin/coordination_smoke.rs  # 冒烟工具（装配真实插件 + 内存替身上游，退出码 0 即通过）
└── tests/                      # 集成 tests/plugin.rs、tests/contract.rs 等；单元 tests/unit/；夹具 tests/support|fixtures/
```

> **对标原稿的删改**：原稿 `subagent/api.rs` 的职责写作"2 个恢复接口路由 + 5 类 SSE 事件发布"——该文件
> 在本仓契约 crate 里只有 `Subagent` trait，REST 路由与 SSE 发布**均未落地**（实现设计 N1/N2）；
> 原稿列的"并行工具上限计数"不在本模块（见 §3.1.6.1 §2.3）。团队子模块的文件（`team/members.rs` 等）
> 只在团队文档中列树。

### 2. 核心 trait 设计

#### 2.1 聚合结构（契约服务槽 + 插件侧协调器）

```rust
// —— 契约 crate：crates/core/contracts/agent-coordination-contracts/src/services.rs ——
/// 协同层对外发布的服务；只持有两个领域端口，不解释端口行为。
pub struct AgentCoordinationService {
    /// 子代理端口。
    pub subagent: Arc<dyn Subagent>,
    /// 团队端口（见团队文档）。
    pub team: Arc<dyn AgentTeam>,
}

impl cordis_rs::Service for AgentCoordinationService {
    /// 服务槽名：不带预留期的 `.v0` 后缀。
    const NAME: &'static str = "codeagent.agent.coordination";
}

// —— 插件 crate：src/subagent/mod.rs ——
/// 协调器的上游依赖，全部按 trait 注入；三种执行形态**各自**一个 `Arc<dyn SubagentExecution>`。
pub struct SubagentPorts {
    pub definition: Arc<dyn SubagentDefinition>,
    pub dispatch: Arc<dyn SubagentDispatch>,
    pub sync: Arc<dyn SubagentExecution>,
    pub background: Arc<dyn SubagentExecution>,
    pub inherited: Arc<dyn SubagentExecution>,
    pub results: Arc<dyn SubagentResults>,
    pub recovery: Arc<dyn SubagentRecovery>,
    pub task_runtime: Arc<dyn TaskRuntimePort>,
    /// 不是端口而是服务句柄：同一进程只应有一个运行时实例。
    pub runtime: Arc<AgentRuntimeService>,
}

/// 子代理协调器：自己不持可变状态（台账在门控里，运行状态在运行时里，任务状态在任务端口里）。
pub struct SubagentCoordinator {
    /// 全部注入的上游依赖；构造之后不再变化。
    ports: SubagentPorts,
}

impl SubagentCoordinator {
    /// 按执行形态取实现：三种实现各自注入，协调器只做选择（不再有对外三态方法）。
    fn execution(&self, form: SubagentForm) -> &Arc<dyn SubagentExecution> {
        match form {
            SubagentForm::Sync => &self.ports.sync,
            SubagentForm::Background => &self.ports.background,
            SubagentForm::InheritFork => &self.ports.inherited,
        }
    }
}

// —— 插件 crate：src/subagent/gating.rs ——
/// 门控：每父会话的运行计数与派发记录 + 每子代理的深度台账；槽位释放时计数递减。
pub struct DispatchGate { /* 内部为 Arc<Counters>：sessions + depths + limits */ }

// —— 插件 crate：src/subagent/types.rs ——
/// 单个父会话的状态；记录在终态之后仍保留（结果、终止与恢复都要读它）。
pub struct ParentSessionState {
    /// 当前运行中的子代理数（= 已占用且未释放的门控槽位数）。
    pub running: u32,
    /// 该父会话名下所有子代理的派发记录，按子代理标识排序。
    pub records: BTreeMap<AgentId, DispatchRecord>,
}
```

> **与设计原稿的差异（裁决 8/13）**：原稿把"任务表 + 并发计数 + 恢复候选"写在聚合结构的
> `sessions: RwLock<HashMap<SessionId, ParentSessionState>>` 上，且恢复候选来自父会话转录扫描。
> 实际由 `DispatchGate` 自持**进程内派发台账**：`DispatchRecord` 是唯一事实源（含 `DispatchPlan`
> 快照，续命按它原样重建 `AgentOptions`）；恢复候选只取**状态为 `Failed` 且 `error_type ∈ {rate_limit,
> api_error, no_response_requested}`** 的记录——`Terminated` 记录可续命（`resume_stopped`）但**永远不是
> 候选**，`Completed`/`Running` 同理。进程重启后台账消失，续命与恢复按 `SessionRecordMissing` 拒绝（实现设计 N10）。

#### 2.2 Subagent trait（对外接口，8 个方法）

```rust
// crates/core/contracts/agent-coordination-contracts/src/subagent/api.rs
/// 端口方法的返回 Future（对象安全；不是 `async fn in trait`，也不用 `#[async_trait]`）。
/// 实现方返回 `Box::pin(async move { .. })`，生命周期 `'a` 同时覆盖 `&'a self` 与借用的入参。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 子代理端口：派发、终止、续命、恢复与查询。实现方是 agent_coordination 插件。
pub trait Subagent: Send + Sync {
    /// 派发：定义解析 → 门控 → 派生 agent_id → create_session/fork_session → run_agent；
    /// 同步形态在本方法内阻塞到结束，后台与继承型受理后立即返回。
    /// 返回 [`DispatchResult`]，按**实际**形态分四支（`Sync`/`Background`/`Inherited`）。
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>>;

    /// 终止：先 `abort(子会话)` 中断活动 Run，再 `dispose(子会话)` 结算排队输入；
    /// 只能由该子代理的父级调用（`NotOwner`）。
    fn terminate<'a>(
        &'a self,
        caller: &'a CallerContext,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, AgentCoordinationError>>;

    /// 续命：给已停止或运行中的子代理追加消息，按「运行中 > 已停止 > 仅有记录」路由。
    fn resume_stopped<'a>(
        &'a self,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>>;

    /// 恢复候选：从进程内派发台账里筛出**状态 `Failed` 且失败类型已知**的记录，给出失败类型与推荐等级。
    /// （`Terminated` 记录可续命，但不是候选。）
    fn query_recovery_candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>>;

    /// 批量恢复：对选定的标识逐个走续命链路，单个失败不影响其余。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>>;

    /// 单个子代理的结果视图（台账 + 运行时报告 + 子会话转录合成）。
    fn get_subagent_result<'a>(
        &'a self,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>>;

    /// 批量等待到终态；超时不是错误，返回当时的观察结果。
    fn wait_subagents<'a>(
        &'a self,
        agent_ids: &'a [AgentId],
        timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>>;

    /// 列出一个父会话下的全部子代理任务。
    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>>;
}
```

> **与设计原稿的差异**：原稿把 `dispatch_sync`/`dispatch_background`/`dispatch_inherited` 当对外方法
> （共 11 个），并且用 `#[async_trait]`。实际交付里**三态是执行层的三个 `SubagentExecution` 实现**
> （`SyncExecution`/`BackgroundExecution`/`InheritedExecution`），由 `plan.form` 在协调器内部选择，
> 对外只有 `dispatch` 一个入口；trait 用 `BoxFuture` 保证对象安全（裁决 6）。返回类型是
> `AgentCoordinationError`（原稿写作 `AgentCollabError`；现名以契约 crate 为准），标识一律 `core_contracts::AgentId`/`SessionId`。

#### 2.3 关键数据结构

```rust
/// 子代理任务状态（F-SA-08 任务状态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubagentStatus {
    /// 已创建、尚未开始
    Pending,
    /// 正在执行
    Running,
    /// 正常完成（终态）
    Completed,
    /// 执行失败（终态）
    Failed,
    /// 被用户、父级或回合中止（终态）
    Terminated,
}

/// 子代理执行形态（三态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentForm {
    /// 同步子代理：跟随父回合，阻塞，不登记任务
    Sync,
    /// 后台子代理：独立任务，可跨回合，经 `TaskRuntimePort` 登记任务
    Background,
    /// 继承型 fork：继承父上下文，强制后台，临时工作区，经 `TaskRuntimePort` 登记任务
    InheritFork,
}

/// 派发输入（F-SA-01 创建子代理任务）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchInput {
    /// 任务描述（用于列表展示和结果通知的简短说明，必填）
    pub description: String,
    /// 任务说明（目标、输入、边界和验收标准，必填）
    pub task_prompt: String,
    /// 代理类型（可选；未指定用通用代理）
    pub agent_type: Option<String>,
    /// 运行方式（可选；`None` 表示由派发层按默认规则决定）
    pub run_mode: Option<RunMode>,
    /// 是否显式请求继承父上下文（继承型 fork）；路由优先级最高的请求。
    ///
    /// `#[serde(default)]`：旧载荷没有这个字段时按"未请求"处理，不会被读成继承型。
    pub inherit_context: bool,
    /// 注册名（运行中续发消息的地址，可选）
    pub register_name: Option<String>,
    /// 隔离方式（可选；当前只支持临时工作区）
    pub isolation: Option<IsolationMode>,
}

/// 父会话视角下的一条子代理任务记录（对外投影）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTask {
    /// 提交给运行时的 submission 标识；尚未受理时为 `None`
    pub submission_id: Option<String>,
    /// 子代理标识（= 子会话标识）
    pub agent_id: AgentId,
    /// 父代理标识：**总是**发起这次派发的调用方代理标识，主会话派发也不例外。
    ///
    /// 字段是 `Option` 为了兼容既有载荷与读不到调用方身份的恢复路径，**不要**理解成
    /// "主会话派发时为 `None`"（派发层固定写 `Some(caller.agent_id)`）。
    pub parent_agent_id: Option<AgentId>,
    /// 父会话标识
    pub parent_session_id: SessionId,
    /// 请求的代理类型名；未指定时为 `None`
    pub agent_type: Option<String>,
    /// 任务描述
    pub description: String,
    /// 派发时确定的执行形态
    pub form: SubagentForm,
    /// 当前状态
    pub status: SubagentStatus,
    /// 任务创建时间 / 最后一次状态更新时间 / 进入终态的时间（未终态为 `None`）
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub terminal_at: Option<DateTime<Utc>>,
}

/// 派发结果（三态分支返回）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "form")]
pub enum DispatchResult {
    /// 同步执行结果
    Sync(SyncResult),
    /// 后台执行结果
    Background(BackgroundResult),
    /// 继承型 fork 结果
    Inherited(InheritedResult),
}

/// 同步执行结果（F-SA-06）
/// 业务投影：content ← RunReport.reply，tool_calls/usage ← RunReport.usage，
/// duration_ms 由执行层计时，agent_id 为子代理 ID（= 子会话 ID），actual_form 说明是否降级同步。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResult {
    /// 最终内容（结果为空时标记"无输出"）
    pub content: Option<String>,
    /// 工具次数
    pub tool_calls: u32,
    /// 时长（毫秒）
    pub duration_ms: u64,
    /// 用量
    pub usage: UsageSummary,
    /// 代理标识
    pub agent_id: AgentId,
    /// 是否实际后台（后台不可用时降级为同步，结果中说明）
    pub actual_form: SubagentForm,
}

/// 后台执行结果（F-SA-07）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackgroundResult {
    /// 代理标识
    pub agent_id: AgentId,
    /// 任务描述
    pub description: String,
    /// 任务说明
    pub task_prompt: String,
    /// 输出位置
    pub output_path: PathBuf,
    /// 结果归属
    pub result_owner: ResultOwner,
    /// 关联的任务编号（`TaskRuntimePort::register` 分配）
    pub task_id: TaskId,
}

/// 继承型 fork 结果（F-SA-12）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InheritedResult {
    /// 代理标识
    pub agent_id: AgentId,
    /// 关联的任务编号（`TaskRuntimePort::register` 分配）
    pub task_id: TaskId,
    /// 临时工作区路径（有变更时保留，无变更时清理）
    pub workspace_path: Option<PathBuf>,
    /// 临时工作区分支信息
    pub workspace_branch: Option<String>,
}

/// 定义层解析结果（内部类型，**不是**对外契约）：执行层只读它，不回查定义目录。
pub struct ResolvedDefinition {
    /// 定义名（展示与诊断用）
    pub definition_name: String,
    /// 定义给出的系统提示词；执行层原样使用
    pub system_prompt: String,
    /// 定义给出的工具策略；`None` 表示不施加白名单或禁用限制
    pub tool_policy: Option<ToolPolicy>,
    /// 定义给出的模型；`None` 表示沿用宿主默认
    pub model: Option<ModelRef>,
    /// 定义给出的会话权限模式（`snake_case` 名称）
    pub permission_mode: Option<String>,
    /// 定义给出的隔离方式；当前只支持临时 git worktree
    pub isolation: Option<IsolationMode>,
    /// 本次运行的最大轮次；`None` 表示不额外限制
    pub max_turns: Option<u32>,
    /// 定义是否要求后台执行（与请求的 `run_mode` 一起参与形态判定）
    pub background: bool,
}

/// 恢复候选（**领域类型**，不再从 core-wire 重导出；字段为下划线命名）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryCandidate {
    /// 子代理标识（= 子会话标识）
    pub agent_id: AgentId,
    /// 失败类型，决定恢复策略
    pub error_type: RecoveryCandidateErrorType,
    /// 推荐等级
    pub status: RecoveryCandidateStatus,
    /// 失败摘要（无内容时写“无输出”）
    pub summary: String,
}

/// 恢复候选的失败类型（序列化 `snake_case`：`rate_limit`/`api_error`/`no_response_requested`）。
///
/// 注意：`api_error` 在这里是**失败类型取值**，不是候选上的布尔字段——原稿的 `api_error: bool`
/// 已删除（可由 `error_type != NoResponseRequested` 推导，留着就是第二个事实源）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryCandidateErrorType {
    RateLimit,
    ApiError,
    NoResponseRequested,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryCandidateStatus {
    RecommendedRetry,
    ManualRetry,
}

/// 单个子代理的恢复执行结果（领域类型）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryAttempt {
    /// 被恢复的子代理标识
    pub agent_id: AgentId,
    /// 这次恢复是否成功
    pub success: bool,
    /// 失败原因；成功时为 `None`
    pub error: Option<String>,
}

/// 恢复管线结果（领域类型）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryPipelineResult {
    /// 每个被受理子代理的恢复结果
    pub attempts: Vec<RecoveryAttempt>,
    /// 未被受理的子代理标识（不在候选中、会话已失效等）
    pub rejected_agent_ids: Vec<AgentId>,
}
```

> **与设计原稿的差异（裁决 1/13）**：原稿把 `RecoveryCandidate`/`RecoveryAttemptResult`/
> `RecoveryStatusEntry`/`RecoveryPipelineResult` 当作 core-wire 的传输形状（camelCase、字段全是 JSON 名、
> 双层可空 `Option<Option<..>>`、带 `statusPayload`）直接重导出。实际交付在契约 crate 里定义**领域类型**，
> 传输形状由 REST 轮次再映射（N1 未落地）；`RecoveryStatusEntry`/`statusPayload` 这两层包装没有被采用。


```rust
/// 子代理结果查询（F-SA-08 任务状态 / 输出文件与查询入口提供分层读取）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentResult {
    /// 代理标识
    pub agent_id: AgentId,
    /// 任务编号；同步子代理没有任务运行时编号时为 `None`
    pub task_id: Option<TaskId>,
    /// 任务状态（Pending/Running/Completed/Failed/Terminated）
    pub status: SubagentStatus,
    /// 最终内容摘要（按 `RESULT_MAX_CHARS` 截断，保留尾部关键信息）
    pub summary: Option<String>,
    /// 输出位置（`TaskRuntimePort::output_ref` 给出的引用；没有输出文件时为 `None`）
    pub output_path: Option<PathBuf>,
    /// 终态时间戳（未终态时为 None）
    pub terminal_at: Option<DateTime<Utc>>,
    /// 用量
    pub usage: Option<UsageSummary>,
    /// 失败原因类型（失败时携带，用于恢复候选识别）
    pub error_type: Option<String>,
}
```

### 3. 上游依赖 trait 清单表

| trait/服务 | 用途 | 子代理如何使用 | 注入方 |
|---|---|---|---|
| `ToolRuntimeService` | 工具注册与执行 | `apply` 注册 `Agent` 工具定义（executor 内嵌）；每次工具调用经 prepare/invoke；guard/审批绑定由权限插件注册 | tool_execution（核心） |
| `SessionService` | 会话创建与查询 | 普通子代理 `create_session(session_id=agent_id, parent_session_id)`；恢复 `open_session`；收尾 `close_session/delete_session` | session_management |
| `SessionForkService` | 会话分叉 | 继承型 fork `fork_session(父 agent_id)` 得到子会话；`list_children` 列子会话 | session-fork |
| `AgentRuntimeService` | 运行调度 | `run_agent` 提交输入；同步 `wait_submission`；终止 `abort`；收尾 `dispose`；查询 `status/list` | agent_runtime |
| `TaskRuntimePort`（本仓契约 crate，provider 待接） | 任务登记/通知 | `is_available/register/mark_running/output_ref/progress/finish/stop`；当前 provider 是 `DisabledTaskRuntime` | Task 插件（`agent-task`，未落地） |
| `SubagentCatalogService` | 代理定义目录 | `get/list` 取定义；按 mode 过滤并映射工具/模型/权限（§2.7） | subagent_management（已实现） |
| 权限与审批（permission + authorization_and_approval） | 权限决策 | 子代理不直接调用；工具调用由 Tool Runtime guard/审批链裁决，后台 ask 无应答即拒绝 | 权限模块 |
| `SettingsProvider` | 配置管理 | 代理定义文件路径解析、门控阈值读取 | 配置管理 |
| `TranscriptService` | 转录读取 | 恢复时读取子会话转录；fork 子会话可选校验 | session_management |

### 4. 跨模块调用关系图

```text
┌─────────────────────────────────────────────────────────────────────┐
│  基层消费者：agent-loop（主代理）/ workflow（agent() 原语）            │
└──────────────────────────────┬──────────────────────────────────────┘
                               │ 通过 ToolRuntimeService 发起工具调用
                               ▼
┌─────────────────────────────────────────────────────────────────────┐
│  ToolRuntimeService（codeagent.tool.runtime）                        │
│  prepare(ToolCall) → guard/审批 → invoke(ToolPreparedCall)           │
│  注册：ToolDefinition(name="Agent")（执行体在定义内，无独立执行绑定） │
└──────────────────────────────┬──────────────────────────────────────┘
                               │ 执行体内部调用 Subagent::dispatch()
                               ▼
┌─────────────────────────────────────────────────────────────────────┐
│                  SubagentCoordinator (子代理子模块)                  │
│  ┌────────────┐  ┌────────────┐  ┌────────────┐  ┌────────────┐    │
│  │ definition │  │  dispatch  │  │ execution  │  │   result   │    │
│  └────────────┘  └────────────┘  └─────┬──────┘  └─────┬──────┘    │
│  ┌────────────┐                       │                │            │
│  │  recovery  │                       │                │            │
│  └────────────┘                       ▼                ▼            │
│        上游服务（均经 Cordis ServiceRef 注入）                        │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────────────────────┐ │
│  │ SessionService│ │SessionFork   │ │ AgentRuntimeService          │ │
│  │ create/open/  │ │ fork_session │ │ run_agent/wait_submission/   │ │
│  │ close/delete  │ │ list_children│ │ abort/dispose/status/list    │ │
│  └──────────────┘ └──────────────┘ └──────────────────────────────┘ │
│  ┌──────────────┐ ┌──────────────┐ ┌──────────────────────────────┐ │
│  │ ToolRuntime  │ │ TaskRuntime  │ │ TranscriptService            │ │
│  │ prepare/invoke│ │ （预留）     │ │ 读取子会话转录（恢复）       │ │
│  └──────────────┘ └──────────────┘ └──────────────────────────────┘ │
└─────────────────────────────────────────────────────────────────────┘
```

**调用链说明**：子代理作为工具（`Agent`）注册到 Tool Runtime。

- **注册**：`apply` 时 `register(scope, ToolDefinition, options)` 并让工具定义自带执行体；
  defer 时先 `unregister(&ToolRegistration)` 再 `drain_registration(&ToolRegistration)`，排空该注册名下的在途调用
  （`drain_execution` 只用于 around/delegate 绑定，本插件不使用）。
- **调用**：agent-loop 的工具阶段由 Loop 统一执行 `prepare → execution_mode → invoke`；`invoke` 落到
  `Agent` 工具内嵌的 executor，executor 内部调 `Subagent::dispatch(input, caller)`。
- **执行**：`dispatch()` 内依次调用五层内部 trait（Definition→Dispatch→Execution→Result；续命/恢复走 Recovery）；
  执行层先 `create_session`/`fork_session` 得到子会话，再 `run_agent` 委托 agent_runtime 驱动模型-工具循环。
- **同步/后台**：同步形态 `wait_submission` 等待终态；后台形态（任务运行时可用时）立即返回，终态由任务侧结算。
- **查询类**：`get_subagent_result/wait_subagents/list_subagents` 不再经工具管线，由 agent-loop 或其他插件经
  `Subagent` trait 直接调用（结果来自进程内台账 + Runtime 报告 + 子会话转录）。

**依赖方向约束**：

- 子代理 → ToolRuntimeService（工具注册/执行）、SessionService/SessionForkService（子会话）、
  AgentRuntimeService（运行）、TaskRuntimePort（Task 落地前恒不可用）；
  这些服务不反向依赖子代理。
- 子代理不反向依赖 agent/server/tui；Agent Team 与 Workflow 复用子代理作为执行底座（通过 `Subagent` trait 调用）。

**权限决策机制**：分两层——①父级调用 Agent 工具这一次的权限：由 Tool Runtime 的 guard + 审批插件裁决
（`authorization_and_approval` 注册的 guard/ask 绑定，子代理自身不声明权限规则）；②子代理运行中每次工具调用：
Loop 用 `(agent_context.agent_id, LoopInput.session_id)` 铸造 `TrustedCaller`，白/黑名单来自
`AgentOptions.tool_policy`，同样走 guard/审批链。subagent 特有门控（嵌套深度/会话并发/模型选择）不在 Tool Runtime，
在 `Subagent::dispatch()` 内部闭环。详见 §3.1.6.11 §2.1。

---

## 3.1.6.5 数据模型设计

### 1. 存储模型说明

本子模块**不涉及数据库表**，也不写 sidecar 状态文件：持久化资产只有**子会话转录**（每个子代理一个会话，
由会话管理维护）。不单独建任务输出文件（输出=子会话转录）；代理定义由 `SubagentCatalogService` 提供（§2.7，已实现）。
**恢复候选不读盘**：来自进程内派发台账（§2.1），进程重启后台账消失。

> **主键与最后更新时间适用性说明**：会话转录以消息序列号为主键（文件 mtime 即最后更新时间）；
> 代理定义文件以路径为主键、frontmatter `name` 为逻辑主键；内存数据结构（派发台账/并发计数/深度台账）
> 纯进程内缓存，不跨重启，也不随父会话转录重建。


### 2. 内存数据结构

#### 2.1 父会话级状态（按父会话 ID 隔离；每个子代理另有独立子会话）

| 数据结构 | 键 | 值 | 说明 |
|---|---|---|---|
| `DispatchGate` | 共享 `Arc<Counters>` | sessions + depths + limits | 门控与台账的唯一入口；克隆共享同一份计数 |
| `Counters.sessions: HashMap<SessionId, ParentSessionState>` | 父会话 ID | ParentSessionState | 每个父会话的运行计数与派发记录；子会话本身由 SessionService 持有 |
| `ParentSessionState.running: u32` | - | u32 | 该父会话当前运行子代理数（上限 10），随 `GateSlot` 释放递减 |
| `ParentSessionState.records: BTreeMap<AgentId, DispatchRecord>` | agentId | DispatchRecord | 派发台账（`plan` 快照 + 状态 + submission/task/摘要/失败类型/时间戳）；终态之后仍保留 |
| `DispatchGate.counters.depths: HashMap<AgentId, u32>` | 子代理 ID | u32 | 每子代理深度台账，供下一次派发算 `depth + 1` |
| `DispatchPlan` | - | 结构体 | 一次派发的执行计划：`agent_id`/`caller`/`parent_session_id`/`parent_agent_id`/`depth`/`form`/定义快照/模型/工具策略/权限模式/隔离/`max_turns`/原始输入 |

> 恢复候选**不再是**独立字段：它由 `records` 里**状态为 `Failed` 且 `error_type ∈ {rate_limit, api_error,
> no_response_requested}`** 的记录算出（推荐/手动由"此后是否已有成功终态"决定）；`Terminated` 记录可续命但
> 不是候选，因此不存在第二个事实源。

#### 2.2 项目级状态

本模块**不缓存代理定义**：定义由 `SubagentCatalogService` 按查询提供（文件来源每次重新扫描），
需要时直接 `get/list`；因此没有按 cwd 的定义缓存表。


#### 2.3 进程级状态（全局只读）

| 数据结构 | 类型 | 说明 |
|---|---|---|
| `MAX_NESTED_AGENT_DEPTH` | `u32` | 嵌套子代理最大深度（默认 5，环境变量可配） |
| `MAX_RUNNING_SUBAGENTS_PER_SESSION` | `u32` | 单会话并发子代理上限（默认 10，环境变量可配） |
| `MAX_PARALLEL_TOOL_CALLS` | `u32` | 单次并行工具调用上限（默认 10）；**不归本模块**：批次内并行度由 `ToolRuntimeService::execution_mode` 与宿主调度决定，插件不读这个变量 |
| `SYNC_BACKGROUND_HINT_MS` | `u64` | 同步转后台提示阈值（约 2 秒） |
| `AUTO_BACKGROUND_MS` | `u64` | 自动后台化阈值（约 2 分钟，仅部署开启时生效） |
| `INHERIT_FORK_MAX_TURNS` | `u32` | 继承型最大轮次（200 轮） |
| `NOTIFICATION_BUDGET` | `NotificationBudget` | 每轮通知预算（5 条/32000 字符；硬上限 200 条/160000 字符） |
| `NOTIFICATION_MAX_CHARS` | `usize` | 单次通知结果上限（约 8000 字符，上限 32000） |
| `BUILTIN_AGENT_TYPES` | `&'static [AgentType]` | 内置代理类型（general-purpose/Explore/Plan/codeagent-guide/statusline-setup/verification） |

### 3. 文件存储格式——子代理定义（`.md`）

定义来源只认 `.cac/agents` 下直接存放的 `.md`（项目级 `<cwd>/.cac/agents`、用户级 `~/.cac/agents`）；
每个文件是一份定义，frontmatter 声明元信息，正文即系统提示。不读取 `.json`、子目录或符号链接；
非法/超限（上限由 `codeagent-extension-assets` 的 `DEFAULT_MAX_FILE_BYTES` 决定）定义跳过。

```markdown
---
name: code-reviewer
description: 审查代码变更并输出分级问题清单
color: blue
model: inherit
background: true
memory: project
isolation: worktree
effort: high
permissionMode: acceptEdits
maxTurns: 30
mode: subagent
tools:
  - Read
  - Grep
  - Glob
  - Bash
disallowedTools:
  - Write
  - Edit
skills:
  - code-review
initialPrompt: 先读取变更，再按严重级别输出问题
mcpServers:
  - repo-tools
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: echo "check"
---
你是一名代码审查代理。先确认变更范围，只报告有证据的问题，按严重级别排序。
```

字段含义见 §3.7；`initialPrompt` 仅 `mode: primary` 的主会话使用，子代理忽略。


### 4. 文件存储格式——父子会话（子代理即子会话）

**会话模型**：普通子代理 `create_session` 时显式指定 `session_id = agent_id`（UUID）、
`parent_session_id = 父会话`；继承型 fork 由 `fork_session(父 agent_id)` 返回新会话 ID，并把它作为
子代理 ID。两者都不使用 `subagents/agent-*.jsonl` 侧链文件。

**磁盘布局**（沿用既有会话转录，不新增文件类型）：

```text
{config_home}/projects/{净化后的cwd}/{父会话ID}.jsonl                     # 父会话转录
{config_home}/projects/{净化后的cwd}/{子代理ID}.jsonl                     # 普通子代理 = 子会话转录
{config_home}/projects/{净化后的cwd}/{fork返回的会话ID}.jsonl             # 继承型 fork 子会话转录（含 forkedFrom）
```

- 子会话转录由 `SessionApi::create_session` / `SessionForkApi::fork_session` 建立，内容由 agent_runtime 的
  Loop 通过 `SessionService::append_message` 写入（与主会话同一路径、同一格式）。
- `fork_session` 复制源会话可达消息并重写身份（会话 ID、parent 链、`forkedFrom` 溯源），源会话不受影响；
  因此 **fork 子代理的消息历史天然继承自父会话**，不需要子代理模块自行复制。
- 父会话转录**不参与恢复候选**：候选只来自进程内派发台账（`DispatchGate` 的 `DispatchRecord`）——取
  **状态 `Failed` 且 `error_type ∈ {rate_limit, api_error, no_response_requested}`** 的记录，再按"此后是否已有
  成功终态"分推荐/手动。转录里**没有**子代理模块自造的 `agentId/errorType` 通知条目。
  > 若界面/历史需要落盘 `task.notification`，那是 Task 插件的对外 payload（`sessionID/task_id/status/
  > output_file/summary` 等字段），仅供展示，**不是**候选来源；两者不要混用。

```json
{"type":"task.notification","properties":{"sessionID":"<父会话>","task_id":"task_bbbb","status":"failed","errorType":"rate_limit","summary":"限流错误"}}
{"type":"task.notification","properties":{"sessionID":"<父会话>","task_id":"task_dddd","status":"completed","summary":"审查完成，发现3个问题"}}
```

### 5. SDK HTTP API 契约数据结构（REST 未落地）

> **实现状态**：本轮交付的是**领域类型**（§3.1.6.4 §2.3），2 个恢复 REST 路由**未落地**（实现设计 N1）。
> 落地时由适配层把领域类型映射成 core-wire 的 camelCase 传输形状；那一步才补 `agentId`/`errorType` 等
> JSON 名与 `deny_unknown_fields`，领域类型保持下划线命名、不绑传输 schema。

恢复候选查询响应是**裸数组**（`RecoveryCandidate[]`）：

```json
[
  {
    "agent_id": "agent_aaaa",
    "error_type": "rate_limit",
    "status": "recommended_retry",
    "summary": "审查变更文件时被限流"
  },
  {
    "agent_id": "agent_cccc",
    "error_type": "api_error",
    "status": "manual_retry",
    "summary": "规划重构方案时服务端 500"
  }
]
```

恢复执行响应（`RecoveryPipelineResult`）：

```json
{
  "attempts": [
    { "agent_id": "agent_aaaa", "success": true, "error": null },
    { "agent_id": "agent_cccc", "success": false, "error": "会话记录缺失，无法重建上下文" }
  ],
  "rejected_agent_ids": []
}
```

- `agent_id` 即子代理的子会话 ID；没有 `taskId`、`candidateIds` 字段。
- 原稿的 `api_error: bool`、`statusPayload`、`output_file` 双层可空均已删除：`api_error` 可由
  `error_type != no_response_requested` 推导（第二个事实源），`outputFile` 走 `SubagentResult.output_path`。

### 6. 恢复记录与状态来源（C9 修订）

**范围**：恢复面向**异步子代理**；同步子代理跟随父回合，不单独恢复（fork 子代理本轮未落地，见 §3.1.6.12）。

**状态与记录来源**：

- 运行期状态：一律查 `AgentRuntimeService.status/list`，由 `AgentInstance` 的状态机负责；
- 任务状态/终态/输出位置：任务运行时端口 `TaskRuntimePort`（`register/mark_running/output_ref/progress/finish/stop`）；
  Task 插件落地前注入 `DisabledTaskRuntime`，不登记任务、不发 `task.*`；
- **恢复候选来源**：进程内派发台账（`DispatchGate` 里的 `DispatchRecord`），不是父会话转录、也不是任务运行归档；
  进程重启后台账消失，续命与恢复按 `SessionRecordMissing` 拒绝（实现设计 N10）；
- 本模块**不维护五态投影、不写 sidecar 状态**；台账只用于运行期门控、结果查询与恢复候选。

**恢复候选**：由台账算出——只取 `status == Failed` 且 `error_type ∈ {rate_limit, api_error, no_response_requested}`
的记录；`error_type` 来自派发失败分类（`SubagentResults::classify_failure`），推荐等级看该候选之后同一父会话是否
已有成功终态（没有 → `recommended_retry`，有 → `manual_retry`）。`Terminated` 记录**不是候选**（但仍可续命）。

**恢复执行**：`batch_recover` 对每个被受理的标识走续命链路（`open_session(子会话)` + `run_agent`，
沿用首次派发的 `AgentOptions` 快照），单个失败记在 `RecoveryAttempt.error` 上，不作为整体错误返回；
未被受理的标识留在 `rejected_agent_ids`。

**`task.notification` 的落盘记录（参考，非候选来源）**：

| 字段 | 说明 |
|---|---|
| agentId | 子代理 ID（= 子会话 ID） |
| agentType | 定义类型；恢复时用于还原定义，缺失降级通用代理 |
| status | `completed` / `failed` / `stopped`（与 `TaskTerminalStatus` 一一对应） |
| errorType | `rate_limit` / `api_error` / `no_response_requested`（失败时） |
| summary | 结果摘要（无输出写“无输出”） |
| outputFile | 任务输出位置（`TaskRuntimePort::output_ref`）；子会话转录仍是权威输出 |
| cancelled | 是否用户主动终止 |
| isRecovery | 是否由恢复产生 |
| timestamp | 终态时间 |

> 该表随任务运行时一起落地（§2.1.1/TODO），是主 agent 可按需落盘的**会话记录**，不是 SSE payload，
> 也**不**作为恢复候选来源。`SubagentStatus::Terminated` 对应 `TaskTerminalStatus::Stopped`（见 §3.1.6.6 §3.2）。


### 7. 交互式标记与 fork 前置判定（C1）

fork（继承型）只在**交互式**运行中可用。标记是 `run_agent` 的**请求字段**，受理时解析并冻结到实例快照，
可按会话/agent 查询。

**契约（agent-runtime-contracts，已落地）**：

- `RunAgentRequest.interactive: Option<bool>`：`None` 或 `Some(true)` = 交互式；`Some(false)` = 无实时答复的
  自动化调用（CLI/headless/SDK server/cron）。受理时 `None` 按 `true` 解析，**随实例快照冻结，后续输入不再改变**。
- `AgentContext.interactive: bool`：冻结值；旧快照缺失时按 `true` 解析。
- `AgentSnapshot.interactive: bool`：`status/list` 暴露。

**查询方式**：`AgentRuntimeService.status(session_id).interactive`。主 agent 的 `agent_id` 与其
`session_id` 同值；子代理的 `agent_id` 是子会话 ID，所以“按 agent ID 查询”等价于
`status(SessionId::from(agent_id))`。

**fork 判定**：派发前取父会话（`parent_session_id`）的 `AgentSnapshot`；`interactive == true` 才允许。
`NotFound`、快照不可用、`interactive == false` → 在 `fork_session` **之前**拒绝
（`AgentCoordinationError::InheritForkNotInteractive`），不产生会话副作用。

**默认与兼容**：缺省 `None` 按 `true`，旧调用方（TUI）行为不变；CLI/headless/SDK server/cron 必须显式传
`Some(false)`。该语义只在实例创建时生效，实例复用/续命沿用首次快照。

**为什么放在 Runtime 请求里**：父级 `AgentOptions` 在子代理侧不可见（工具调用只带 caller 身份）；
放进 `run_agent` 请求并由 Runtime 冻结，只有“一个事实源”，`status` 即可查。


---

## 3.1.6.6 接口设计

### 1. interface 设计（内部 trait 契约）

#### 1.1 Subagent

| 属性 | 值 |
|---|---|
| 接口名 | Subagent（契约 crate `subagent/api.rs`） |
| 接口职责 | 子代理派发、终止、续命、恢复与查询——定义层/派发层/执行层(同步/后台/继承型)/结果与生命周期/恢复续命；三态是实现细节，不在端口上 |
| 调用方 | 派发/终止/续命：Tool Runtime 的 `invoke` → `Agent` 工具执行体；查询类：agent-loop 等经 trait 直接调用 |
| 被调用方 | `SubagentCoordinator`（插件 `src/subagent/mod.rs`） |
| 方法签名 | 8 个方法，全部 `fn .. -> BoxFuture<'a, T>`（对象安全，不用 `#[async_trait]`）：`dispatch(input, caller)`、`terminate(caller, agent_id)`、`resume_stopped(agent_id, message)`、`query_recovery_candidates(parent_session)`、`batch_recover(parent_session, agent_ids)`、`get_subagent_result(agent_id)`、`wait_subagents(agent_ids, timeout)`、`list_subagents(parent_session)` |
| 入参 | `DispatchInput { description, task_prompt, agent_type?, run_mode?, inherit_context, register_name?, isolation? }` + `CallerContext { session_id, agent_id, agent_type? }` |
| 出参 | `Result<DispatchResult, AgentCoordinationError>`（`Sync(SyncResult)` / `Background(BackgroundResult)` / `Inherited(InheritedResult)`，按实际形态） |
| 异常约定 | `AgentCoordinationError`：NestedDepthExceeded / ConcurrencyExceeded / MissingField / AgentTypeNotFound / AgentModeNotSubagent / CatalogueUnavailable / UnsupportedModelAlias / InheritForkNotInteractive / NestedAsyncSubagentNotAllowed / BackgroundUnavailable / NotOwner / AgentNotFound / SessionRecordMissing / SessionNotFound / Runtime / Task / Internal / Cancelled；上游 AgentError/SessionError/ForkError 按 §3.1.6.9 映射 |
| 备注 | 以 `ToolDefinition(name="Agent")` 注册到 Tool Runtime，执行体在插件内；`dispatch()` 内部：定义解析 → 门控（`DispatchGate`）→ 派生 agent_id(UUID) → `create_session`/`fork_session` → `run_agent`；同步再 `wait_submission` |

**派发类方法清单**（经 Tool Runtime 的 invoke 调用）：

| 方法 | 入参 | 出参 | 说明 |
|------|------|------|------|
| dispatch | DispatchInput + CallerContext | DispatchResult（Sync/Background/Inherited） | 唯一派发入口；三态由 `plan.form` 在内部选执行实现 |
| terminate | caller, agent_id | TerminateResult | `abort(子会话)` + `dispose(子会话)`；排队输入一并结算；会话保留可恢复 |
| resume_stopped | agent_id, message | ResumeResult | open_session → run_agent（复用首次派发的 AgentOptions 快照） |
| batch_recover | parent_session, agent_ids | RecoveryPipelineResult | 逐个续跑；不受理的进 `rejected_agent_ids` |
| query_recovery_candidates | parent_session | Vec\<RecoveryCandidate\> | 进程内派发台账里的失败/被终止记录 |

**查询类方法清单**（不经 Tool Runtime，经 trait 直接调用）：

| 方法 | 入参 | 出参 | 说明 |
|------|------|------|------|
| get_subagent_result | agent_id | SubagentResult | 台账 + Runtime 报告 + 子会话转录；摘要按 `RESULT_MAX_CHARS` 截断 |
| wait_subagents | agent_ids, timeout? | Vec\<SubagentResult\> | 批量等待多个子代理终态，超时返回当前态 |
| list_subagents | parent_session | Vec\<SubagentTask\> | 按父会话查询派发台账 |

#### 1.2 SubagentDefinition（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentDefinition |
| 接口职责 | 定义层——从 `SubagentCatalogService` 按 `agent_type` 取定义，校验 mode 并把定义映射成 `ResolvedDefinition`（发现/解析/同名裁决由 subagent-management 负责） |
| 调用方 | `DispatchLayer`（派发前取定义） |
| 被调用方 | `DefinitionLayer`（服务 `codeagent.subagent.catalog`） |
| 方法签名 | `fn resolve_definition<'a>(&'a self, agent_type: Option<&'a str>, caller: &'a CallerContext) -> BoxFuture<'a, Result<ResolvedDefinition, AgentCoordinationError>>` |
| 入参 | `agent_type: Option<&str>`（`None` 走内置 `general-purpose`）；`caller` 目前不参与解析，保留为调用方一路带下去的形状 |
| 出参 | `Result<ResolvedDefinition, AgentCoordinationError>`（定义名/系统提示/工具策略/模型/权限模式/后台标志/最大轮次） |
| 异常约定 | AgentTypeNotFound / AgentModeNotSubagent / CatalogueUnavailable / UnsupportedModelAlias |
| 备注 | mode 只接受 subagent/all；`Primary` 拒绝且不回退通用代理；每次派发都按当前目录重新解析，不缓存 |

#### 1.3 SubagentDispatch（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentDispatch |
| 接口职责 | 派发层——形态判定、深度计算与门控的唯一入口，产出执行计划与已占用的门控槽位 |
| 调用方 | `SubagentCoordinator::dispatch` |
| 被调用方 | `DispatchLayer`（`subagent/dispatch.rs`） |
| 方法签名 | `fn route_and_gate<'a>(&'a self, resolved: ResolvedDefinition, input: &'a DispatchInput, caller: &'a CallerContext) -> BoxFuture<'a, Result<PlannedDispatch, AgentCoordinationError>>` |
| 入参 | 已解析定义、派发输入、调用方上下文；本方法不回查定义目录 |
| 出参 | `PlannedDispatch { plan: DispatchPlan, slot: GateSlot }`（槽位在 `execute` 返回后立即归还） |
| 异常约定 | NestedAsyncSubagentNotAllowed（嵌套层请求后台或继承）/ BackgroundUnavailable（继承型要后台而宿主给不出）/ NestedDepthExceeded / ConcurrencyExceeded / MissingField |
| 备注 | 任何失败都不产生计划、不占用槽位、不创建会话；「并行工具」由 Tool Runtime 的 `execution_mode` 决定，不在此层限制 |

#### 1.4 SubagentExecution（内部 trait，三个实现）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentExecution |
| 接口职责 | 执行层——把一份 `DispatchPlan` 落实成一次运行（先建子会话，再委托 `run_agent`） |
| 调用方 | `SubagentCoordinator::execution(form)` |
| 被调用方 | 三个实现各自注入：`execute_sync::SyncExecution` / `execute_background::BackgroundExecution` / `execute_inherited::InheritedExecution` |
| 方法签名 | `fn execute<'a>(&'a self, plan: DispatchPlan) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>>` |
| 入参 | plan: DispatchPlan（含父会话 ID、父 agent ID、子代理 ID、深度、形态、模型、工具策略、权限模式、隔离方式、`max_turns`） |
| 出参 | `Result<DispatchResult, AgentCoordinationError>` |
| 异常约定 | 上游失败按 `crate::error` 映射；执行侧取消 → `Cancelled`，失败 → `Runtime`；继承型缺后台能力 → `BackgroundUnavailable`，分叉持久化失败 → `Internal` |
| 备注 | 普通子代理 `create_session(session_id=agent_id)`，继承型 `fork_session`；后台/继承型 `TaskRuntimePort::register`，同步不登记；**继承型本轮不建临时 worktree**，`workspace_path`/`workspace_branch` 恒为 `None`（隔离未落地） |

#### 1.5 SubagentResults（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentResults |
| 接口职责 | 结果与生命周期层——台账的唯一写入口，也是查询、列表与批量等待的来源 |
| 调用方 | 协调器（成功/失败结算）与三个执行实现（登记终态、记录任务编号） |
| 被调用方 | `ResultLayer`（`subagent/result.rs`） |
| 方法签名 | `register(plan) -> SubagentTask`、`notify_terminal(agent_id, status, summary)`、`get_result(agent_id) -> SubagentResult`、`wait_many(agent_ids, timeout)`、`list(parent_session)`、`record(agent_id) -> DispatchRecord`、`classify_failure(agent_id, error_type)`、`attach_task(agent_id, task_id)`，全部返回 `BoxFuture<Result<_, AgentCoordinationError>>` |
| 异常约定 | 没有记录 → AgentNotFound；`notify_terminal` 的 `status` 不是终态（`Completed`/`Failed`/`Terminated`）→ Internal |
| 备注 | 首个终态生效、重复通知 no-op；摘要在 `notify_terminal` 内按 `RESULT_MAX_CHARS` 截断；去重/预算规则仍随 Task 落地（§3.1.6.12） |

#### 1.6 SubagentRecovery（内部 trait）

| 属性 | 值 |
|---|---|
| 接口名 | SubagentRecovery |
| 接口职责 | 续命与恢复——续跑已停止的子代理、算恢复候选、批量恢复 |
| 调用方 | `SubagentCoordinator` |
| 被调用方 | `RecoveryLayer`（`subagent/recovery.rs`） |
| 方法签名 | `resume_stopped(agent_id, message) -> ResumeResult`、`candidates(parent_session) -> Vec<RecoveryCandidate>`、`batch_recover(parent_session, agent_ids) -> RecoveryPipelineResult`，全部返回 `BoxFuture<Result<_, AgentCoordinationError>>` |
| 入参 | `agent_id`/`message`/`parent_session`/`agent_ids`（标识一律 `core_contracts::AgentId`/`SessionId`） |
| 出参 | `ResumeResult`（终态与新的 submission 标识）、`Vec<RecoveryCandidate>`、`RecoveryPipelineResult` |
| 异常约定 | `SessionRecordMissing`（台账没有记录，含进程重启）+ `Internal`（记录不是已停止状态，例如并发续命已占位）——**不存在** `AlreadyAbandoned`/`Expired`；`AgentError::NotFound/Disposed` 按"拒绝恢复"映射 |
| 备注 | 路由：运行中>已停止>有记录；实现为 `open_session(子会话)` + `run_agent`（同步分支加 `wait_submission`），不复用任何后台恢复接口；候选只来自进程内台账，续命自己写入的分类不构成候选 |

### 2. 对外 API 接口设计（SDK HTTP API，2 个恢复接口）

> **实现状态：⛔ 未落地（实现设计 N1）。** 两个路由与 handler 都不在本轮交付范围内；域侧能力
> （`query_recovery_candidates` / `batch_recover`）已经在契约端口里可用，因此 REST 落地时只需加适配层。
> 本节保留设计原文，字段名与信封按 `core-openapi` 的 `session.subagent_recovery_list` /
> `session.resumeSubagent` 与 `core-wire` 的 `RecoveryCandidate` / `RecoveryPipelineResult` 为准；
> 文档不再自造 `candidateIds`、`results`、`taskId`、`failureReason` 等字段。运行期路径前缀为 `/api/v2`（由宿主统一挂载）。

#### 2.1 子代理恢复候选查询

| 属性 | 值 |
|---|---|
| API名称 | 子代理恢复候选查询 |
| Method | GET |
| URL | /api/v2/session/{sessionID}/subagent-recovery/candidates |
| 入参 | ?directory=&workspace=（全部可选） |
| 出参 | `RecoveryCandidate[]`（**裸数组**，不是 `{ candidates: [...] }`） |
| 鉴权方式 | 统一鉴权（宿主/server 承担，scope `sessions:read`） |
| 调用方 | SDK 客户端 / TUI |
| 备注 | 候选来自进程内派发台账（不是转录扫描），因此**实例已驱逐仍在台账里时可以调用**；进程重启后台账消失，返回空列表 |

**入参定义**：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionID | string（path） | 是 | 会话 ID（UUID） | 查询哪个父会话的恢复候选 |
| directory | string（query） | 否 | 工作目录路径 | 省略则查当前工作目录 |
| workspace | string（query） | 否 | 工作区标识 | 省略则查当前工作区 |

**出参定义**（元素 `RecoveryCandidate`；域类型字段见 §3.1.6.4 §2.3，REST 落地时映射为 camelCase）：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| agentId | string | 是 | 子代理 ID（= 子会话 ID） | 子代理标识 |
| errorType | string | 是 | `rate_limit` / `api_error` / `no_response_requested` | 失败类型，用于推荐等级判定 |
| status | string | 是 | `recommended_retry` / `manual_retry` | 推荐重试 / 手动重试（对应旧文档的推荐/手动恢复） |
| summary | string | 是 | 自由文本 | 失败摘要 |

#### 2.2 子代理恢复执行

| 属性 | 值 |
|---|---|
| API名称 | 子代理恢复执行 |
| Method | POST |
| URL | /api/v2/session/{sessionID}/subagent-recovery |
| 入参 | `{ "agentIds": string[] }`（非空数组，元素非空字符串） |
| 出参 | `RecoveryPipelineResult { attempts, rejectedAgentIds }`（领域类型，无 `statusPayload`） |
| 鉴权方式 | 统一鉴权（宿主/server 承担，scope `sessions:write`） |
| 调用方 | SDK 客户端 / TUI |
| 备注 | 逐个对子会话调用 `run_agent` 续跑；单个失败不影响其余；需运行时上下文 |

**入参定义**：

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionID | string（path） | 是 | 会话 ID（UUID） | 恢复哪个父会话下的子代理 |
| directory | string（query） | 否 | 工作目录路径 | 与候选查询一致 |
| workspace | string（query） | 否 | 工作区标识 | 与候选查询一致 |
| agentIds | string[]（body） | 是 | 非空、元素非空 | 要恢复的子代理 ID 列表 |

**出参定义**：

| 字段 | 类型 | 必填 | 含义 |
|------|------|:---:|------|
| attempts | `RecoveryAttempt[]` | 是 | 每个 agentId 一条：`{ agentId, success, error? }` |
| rejectedAgentIds | string[] | 是 | 未受理的 ID（不在候选中、会话已失效等），**不返回 404** |

**错误码定义**（沿用 `plugin-http` 统一错误信封）：

| HTTP 状态码 | 错误码 | 含义 | 触发条件 |
|:---:|------|------|---------|
| 400 | INVALID_INPUT | 入参非法 | agentIds 为空或元素为空串 |
| 404 | SESSION_NOT_FOUND | 父会话不存在 | sessionID 不存在或已销毁 |
| 500 | RECOVERY_PIPELINE_ERROR | 恢复管线失败 | 恢复过程出现不可归因的内部错误（Rust panic/IO 等） |

**实现归属与前置条件**：

1. 路由与 handler 属 http-server/SDK 交付单元（**本轮未落地**）；域能力（`query_recovery_candidates`/
   `batch_recover`）与领域类型已在本仓契约 crate 与插件里可用。
2. 候选来源：进程内派发台账（`RecoveryLayer::candidates`），**不**扫父会话转录、**不**查任务运行归档。
3. **errorType 映射（C8）**：`ErrorCategory::RateLimited → rate_limit`；其余模型侧错误
   （`Timeout/Unavailable/Validation/...`）→ `api_error`；**未发生模型请求**（`CancelledBeforeStart`、
   LoopStart 失败）→ `no_response_requested`。原稿的 `apiError` 布尔字段已删除，需要时由
   `errorType != no_response_requested` 推导。
4. **status 分类**：同一 agentId 之后已有成功终态 → `manual_retry`；否则 `recommended_retry`。
   续命自己写入的分类（`closing`/`run_failed`/`start_failed`/`faulted`/`cancelled`）不构成候选。
5. 恢复执行：`batch_recover` 对每个被受理的标识走续命链路（`open_session` + `run_agent`），
   不重新登记任务、不复用编号。
6. 已废弃的旧字段：`candidateIds`、`taskId`、`results[].failureReason`、`summary`（恢复结果侧）、
   `apiError`（布尔）、`statusPayload`（套在结果外面的一层包装）。


### 3. SSE 事件设计（5 类）

> **实现状态（A3：预留）**：本节 5 类事件中，只有 `message.part.delta/updated` 由 agent_runtime 真实发布；
> `task.*` 四类事件**没有发射方、没有 SSE 映射**，字段表（§3.2）是草案，落地时必须按
> `core-wire/src/events/task/mod.rs` 校正（已知差异：`task.started` 必填 `description`、无 `agentId/isRecovery`；
> `task.notification` 必填 `output_file/summary`、状态是 `completed/failed/stopped`、字段是 `cancelled`；
> `task.progress` 的 `usage` 是 map、字段是 `last_tool_name`；`message.part.delta` 是
> `messageID/partID/field/delta`，另有 `message.part.updated`）。

#### 3.1 事件总览

| 事件 | 功能说明 | 触发时机 | 不触发 | 实现归属 |
|---|---|---|---|---|
| task.started（任务开始） | 任务注册成功后发布，标记任务开始并关联父会话 | 任务注册成功；恢复后重新注册；后台和继承型发布（同步不登记任务，不发布） | 运行中重复注册；注册或前置校验失败 | **Task 插件**发布（`TaskRuntimePort::register` 受理后） |
| task.progress（任务进度） | 任务运行中发布，汇报工具调用、用量和当前进度 | 完成一次工具调用轮次；产生新的用量或最近工具信息 | 无新工具轮次或进度变化；任务已进入终态 | **Task 插件**发布（执行层每轮调 `TaskRuntimePort::progress`） |
| task.notification（任务通知） | 任务进入终态后发布，携带摘要和输出位置 | 完成、失败、被终止、回退放弃、恢复后再次进入终态 | 仍在运行；同一任务已发布终态；任务未注册 | **Task 插件**发布（执行层终态调 `TaskRuntimePort::finish`） |
| task.subagent_idle（子代理空闲） | 所有直接子代理都不再运行时发布 | 最后一个直接子代理完成、失败或终止；运行计数从大于零变为零 | 还有直接子代理在运行；只有未计入后台计数的同步前台子代理 | **Task 插件发布**（并发计数归零时，见 §3.1.6.12）；本模块不发射 |
| message.part.delta（消息片段增量） | 子代理模型输出文本或思考增量时发布 | 流式返回文本增量或思考增量 | 非流式返回；无文本或思考增量；工具结果整段返回；任务未运行或已终态 | **agent_runtime** 发布（驱动循环中流式输出增量） |

#### 3.2 事件 payload 字段定义

**task.started**——任务开始

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 任务运行时分配的任务编号 |
| sessionId | string | 是 | 会话 ID | 关联的父会话标识 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| type | string | 是 | subagent/teammate | 任务类型（子代理/队友） |
| isRecovery | bool | 是 | true/false | 是否恢复（恢复后重新注册标记恢复，复用原编号） |

**task.progress**——任务进度

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 关联的任务编号 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| usage | object | 是 | {inputTokens, outputTokens, totalTokens} | 当前用量（输入/输出/总 token 数） |
| lastTool | string | 否 | 工具名（如 Bash/Read/Write） | 最近一次调用的工具名（无新工具轮次时无此字段） |

**task.notification**——任务通知（终态）

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 关联的任务编号 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| status | string | 是 | completed/failed/stopped | 终态状态（完成/失败/被终止）：与 `TaskTerminalStatus::{Completed,Failed,Stopped}` 一一对应 |
| summary | string | 否 | 自由文本 | 结果摘要（完成时携带，约 8000 字符上限） |
| output_file | string | 否 | 文件路径 | 输出位置（`TaskRuntimePort::output_ref` 给出的引用，不是符号链接） |
| errorType | string | 否 | rate_limit/server_error/network/client_error/unknown | 失败原因类型（失败时携带，用于恢复候选识别） |
| isCancelled | bool | 否 | true/false | 是否用户终止（终止时携带 true，区分用户取消与系统清理） |

> **状态映射**：`SubagentStatus::Terminated` ↔ `TaskTerminalStatus::Stopped`（契约 `ports.rs` 的文档注明了这条对应）；
> `SubagentStatus::Completed/Failed` 分别对应 `TaskTerminalStatus::Completed/Failed`。通知里写的是
> `completed|failed|stopped`，不要写 `terminated`。

**task.subagent_idle**——子代理空闲

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| sessionId | string | 是 | 会话 ID | 会话标识 |

**message.part.delta**——消息片段增量

| 字段 | 类型 | 必填 | 取值范围 | 含义 |
|------|------|:---:|---------|------|
| taskId | string | 是 | 任务编号 | 关联的任务编号 |
| agentId | string | 是 | 代理标识 | 子代理标识 |
| text | string | 是 | 自由文本 | 增量文本内容 |
| isThinking | bool | 是 | true/false | 是否思考增量（true=思考增量，false=文本增量） |

#### 3.3 事件实现归属说明（预留，未实现）

> **状态**：`task.*` 四类事件当前**没有发射方、没有 SSE 映射**；`message.part.*` 由 agent_runtime 发布
> （进程内事件名 `agent-runtime/message-part-delta|updated`），但字段以 `core-wire` 为准（见 §3.2 的草案说明）。

| 事件 | 计划发射方（预留接线） | 发布时机 | 当前是否会出现在 SSE |
|------|--------|---------|------|
| task.started | Task 插件（`TaskRuntimePort::register` 受理后） | 登记任务后 | 否（Task 未落地） |
| task.progress | 执行层每轮调 `TaskRuntimePort::progress`，由 Task 插件 emit | 每轮工具调用后 | 否 |
| task.notification | 执行层汇总终态调 `TaskRuntimePort::finish`，由 Task 插件 emit | 终态 | 否 |
| task.subagent_idle | **Task 插件**（并发计数归零） | 计数归零 | 否（建议改为填 `session.idle.runningSubagents`） |
| message.part.delta / updated | agent_runtime（Loop 流式输出/内容块快照） | 运行时 | 是（已在 bootstrap 映射） |

**落地时必须做的**：按 wire DTO 校正字段、在 bootstrap 补 4 个 `EventMapping`、统一空闲事件语义。

#### 3.4 事件通用约束

- 事件由真实状态变化触发，先更新登记信息再推送；同一变化只发一次
- 事件丢失时界面可通过查询接口恢复
- 新增事件类型只能追加，不得改名
- 事件名、字段和枚举不可变；新增字段只能追加；旧客户端忽略未知字段，新客户端容忍缺失字段

### 4. Control 通道设计

| 方法 | 入参 | 出参 | 说明 |
|---|---|---|---|
| recoverSubagent | { sessionId, agentIds: string[] } | { attempts: RecoveryAttempt[], rejectedAgentIds: string[] } | 恢复子代理（等价于 POST `/api/v2/session/{sessionID}/subagent-recovery`）：对每个 agentId 用其子会话调用 `run_agent`，不再新登记任务 |
| terminateSubagent | { agentId } | { disposition: AbortDisposition, runId? } | 终止子代理：经任务表定位子会话后 `abort(subagent_session_id)`；彻底停止用 `dispose` |

---

## 3.1.6.7 可观测设计

| 类别 | 内容 | 说明 |
|---|---|---|
| 日志 | 运行日志：子代理派发记录 agentId+sessionId+description+agentType+nestedDepth+form+关联taskId | 由可观测模块提供 API，本模块直接调用写入，级别 INFO |
| 日志 | 运行日志：子代理终态记录 agentId+sessionId+status+durationMs+toolCalls+summary | 由可观测模块提供 API，本模块直接调用写入，级别 INFO |
| 日志 | 运行日志：恢复记录 sessionId+candidateCount+recoveredCount+failedCount | 由可观测模块提供 API，本模块直接调用写入，级别 INFO |
| 日志 | 审计日志：恢复接口调用记录 method+path+sessionId+agentIds+result+timestamp | 由可观测模块提供 API，本模块直接调用写入 audit JSONL |
| 日志 | 错误日志：Rust panic/IO 异常/门控拒绝/工作区创建失败记录原因与上下文 | panic 由 worker 边界收敛为 `WorkerFaulted`/`InstanceFaulted` 后记录；级别 ERROR；属性不含提示词、模型响应、文件内容与工具参数/输出 |
| 遥测 | 子代理派发 span=subagent.dispatch，携带 agentId/sessionId/type/nestedDepth/form/latency | 接入 OpenTelemetry，首期全量采样；通过 OTLP 上报 APM |
| 遥测 | 子代理执行 span=subagent.execute，携带 agentId/form/durationMs/toolCalls | 接入 OpenTelemetry；执行耗时 P99 > 2min 告警（可能应转后台） |
| 遥测 | 子代理恢复 span=subagent.recovery，携带 sessionId/candidateCount/recoveredCount/latency | 接入 OpenTelemetry；恢复失败率 > 20% 告警 |
| 指标 | subagent.dispatch.qps（10s 上报）、subagent.dispatch.latency P99 | P99 > 100ms 告警（派发门控过慢） |
| 指标 | subagent.nested_depth.max、subagent.concurrency.current | nested_depth.max 接近 5 告警；concurrency.current 接近 10 告警 |
| 指标 | subagent.terminal_rate（按状态分：completed/failed/terminated） | failed_rate > 30% 告警（可能限流或配置问题） |
| 指标 | subagent.recovery.success_rate、subagent.recovery.candidate_count | success_rate < 50% 告警；candidate_count > 10 告警（频繁中断） |
| 指标 | subagent.notification.budget_usage | budget_usage 接近硬上限告警（通知过多） |
| 打点上报 | 子代理派发行为上报 sessionId+agentType+nestedDepth+form+status+latency+taskId | MQS 异步上报，失败落本地文件定时重投；脱敏后入湖 |
| 打点上报 | 子代理恢复上报 sessionId+candidateCount+recoveredCount+failedCount+reasons | MQS 异步上报；用于检测中断恢复场景 |
| 打点上报 | 继承型 fork 上报 sessionId+workspaceCreated+hasChanges+workspaceRetained | MQS 异步上报；用于检测继承型使用模式与工作区清理情况 |

---

## 3.1.6.8 DFX 设计

| DFX 维度 | 设计要点 | 实现方式 |
|---|---|---|
| 性能 | 子代理派发热路径 P99 < 50ms | Rust 原生性能 + 派发门控用 `AtomicU32` 计数 + `RwLock` 读多写少 |
| 性能 | 代理定义缓存避免频繁读盘 | 项目级 `AgentDefinition` 用 `Arc` copy-on-write，定义文件变更后重新加载 |
| 性能 | 子代理任务表查询 O(1) | `HashMap<AgentId, SubagentTask>` 直接索引 |
| 性能 | 事件发布零阻塞 | `ctx.emit` 与 SSE 映射是 fire-and-forget，发布失败仅日志记录，不阻塞主流程 |
| 性能 | 通知预算控制避免淹没父级 | 每轮 5 条/32000 字符，超出推迟到下一轮；硬上限 200 条/160000 字符 |
| 性能 | 同步转后台提示不影响主流程 | 约 2 秒提示，不强制切换；自动后台仅部署开启时生效 |
| 安全 | 权限逐次判定 | 子代理每次工具调用走 `PermissionDecision` trait；父级"已批准"不作免检依据 |
| 安全 | 后台子代理无界面权限处理 | 走自动决策钩子，无决定则拒绝，不得默认放行 |
| 安全 | 权限模式 6 档 | default/acceptEdits/bypassPermissions/plan/dontAsk/auto；定义显式声明优先，父级模式按规则继承 |
| 安全 | 子代理输出文件不跟随快捷方式 | 读取入口限定在会话输出目录（`TaskRuntimePort::output_ref` 给出的引用），不跟随无关快捷方式 |
| 安全 | 完成通知内容转义 | 通知内容必须做转义，防止子代理输出伪造通知结构 |
| 安全 | 终止操作校验归属 | 终止必须校验任务归属，避免跨会话或跨父级误杀 |
| 安全 | 隔离区不删除有未提交变更的目录 | 有变更时保留并返回路径，不删除 |
| 安全 | Rust 内存安全 | 所有权+借用检查编译期保证；worker 边界把 panic 收敛为 `WorkerFaulted`/`InstanceFaulted`；不使用 `unsafe`（除必要系统调用并注释论证） |
| 安全 | 恢复候选不自动触发 | 无 CLI 自动触发点，必须显式调用；防止误恢复 |
| 可靠性 | Rust panic 不传染 | panic 在 worker 边界收敛为 `WorkerFaulted`/`InstanceFaulted`，子代理按失败终态处理并清理实例，不传染调用方 |
| 可靠性 | 续命与恢复隔离 | 单个候选续跑失败记录失败原因，不影响其余候选 |
| 可靠性 | 会话结束批量清理 | Task 侧按会话清理任务与并发槽位（`TaskRuntimePort` 落地后生效；当前 provider 恒不可用） |
| 可靠性 | 通知去重 | 同一任务只接受第一个终态，重复完成/失败不重复通知 |
| 可靠性 | 回退放弃不投递通知 | 被回退标记的任务不投递完成通知，但仍需关闭状态 |
| 可靠性 | 继承型临时工作区创建失败不回退 | 失败则任务失败并说明原因，不使用主工作区兜底 |
| 可维护性 | trait 抽象 + 依赖注入 | 上游依赖通过 trait 注入，便于单元测试 mock；五层内部 trait 解耦，便于独立演进 |
| 可维护性 | 错误类型结构化 | `thiserror` 派生 `AgentCoordinationError` 枚举，对外暴露结构化错误码 |
| 可维护性 | 测试覆盖 | 每个 trait 实现配套 `.spec.rs` 单元测试；覆盖路由优先级/门控/三态执行/通知去重/恢复等关键路径 |
| 可移植性 | 跨平台路径处理 | `dunce` 处理 Windows UNC 路径 |
| 可移植性 | 与 native workspace 一致 | 使用 `native/Cargo.toml` workspace 依赖版本，避免版本漂移 |

---

## 3.1.6.9 资产兼容

本章节描述子代理子模块 Rust 重构对现有资产的兼容性影响。重构核心约束是"保证当前已提供的子代理相关功能保持不变"。

### 1. 会话持久化兼容

描述重构后是否会改变现有会话相关资产的持久化形态——子代理任务记录、会话记录（恢复候选来源）等资产是纯内存还是落盘、落盘格式是否变化。

**结论**：**新增一类持久化资产**：子会话（每个子代理一个会话，`parent_id` 指向父会话，转录沿用既有
`projects/<净化目录>/<session_id>.jsonl` 格式）。**恢复候选不落盘**：它只来自进程内派发台账，进程重启后
按 `SessionRecordMissing` 拒绝续命——因此父会话转录**不新增**子代理自造的 `task.notification` 记录。
父会话删除不自动级联子会话；导出默认不含子代理。

### 2. 文件写入兼容

描述重构后是否会改变现有文件写入资产的格式和写入方式——代理定义（.md/.json）的字段结构、会话记录的格式是否变化；写盘触发时机是否变化。

**结论**：既有格式不变，**新增**子会话转录文件；父会话转录新增通知记录条目（沿用追加写与既有字段）。
不新增 sidecar 文件，不改变主会话转录格式与写盘时机。

### 3. 接口规格兼容

描述重构后是否会改变现有对外暴露的接口规格——2 个恢复 HTTP API 的 URL/Method/入参/出参/鉴权、5 类 SSE 事件的 payload 字段、Control 通道方法的入参出参是否变化。

**结论**：**按既有规格对齐**。恢复接口的 URL/Method/入参/出参以 `core-openapi` 的
`session.subagent_recovery_list` / `session.resumeSubagent` 为准（`agentIds` → `RecoveryPipelineResult`），
本设计原稿的 `candidateIds`/`results`/`taskId` 字段属误写，已修正；SSE 事件族与 Control 通道的名称/语义不变。
这两个路由与 5 类 SSE 事件**本轮未落地**（实现设计 N1/N2）；落地时由 http-server/SDK 交付单元注册路由、
由 bootstrap 补 `EventMapping`，并复用 `plugin-http` 错误信封。域侧能力与领域类型已可用。

### 4. 内部逻辑变化

描述重构后子代理内部逻辑是否有行为变化——路由优先级、定义来源优先级、模型优先级、隔离优先级、同步后台优先级、权限提示优先级、派发门控阈值、状态机、通知去重与预算、恢复分类等逻辑是否变化。

**结论**：功能行为兼容。有四类非破坏性变化需关注：

1. **调用链路变化**：工具注册与执行从“直接调用工具模块”变为 `ToolRuntimeService` 的
   `register/prepare/invoke`；运行从“子代理自建循环”变为委托 `AgentRuntimeService`；子会话创建走
   `SessionService`/`SessionForkService`。对消费方透明（`Subagent` trait 签名不变），但需验证跨插件服务调用稳定性。
2. **会话模型变化**：子代理 = 子会话（普通子代理 `session_id = agent_id`，fork 子代理用 fork 返回的会话 ID），
   **新增**会话类持久化资产（子会话转录），不再使用 `subagents/agent-*.jsonl` 侧链文件；任务登记经
   `TaskRuntimePort`（Task 插件未落地时降级为不登记），恢复改为对子会话 `run_agent`。
3. **错误对象形态变化**：抛 Error 对象 → 返回 `AgentCoordinationError` 结构化枚举；内部按 `AgentError`/
   `SessionError`/`ForkError` 分类映射。依赖 Error 的 `message`/`stack` 属性的消费方需适配。
4. **日志输出通道变化**（原日志模块 → 可观测模块 API）：日志内容和级别一致，输出通道变更。

### 5. TUI 影响兼容

描述重构后对 TUI 的影响——TUI 消费子代理模块的哪些能力、消费方式是否有变化。

TUI 当前消费子代理模块的方式：
- **子代理面板**：通过 SSE 事件感知子代理开始/进度/完成、通过恢复接口查询/执行恢复
- **事件订阅**：通过 SSE 事件族感知子代理状态变化

**结论**：TUI 完全兼容。重构后 TUI 消费子代理模块的方式（HTTP API / SSE 事件 / Control 通道）和接口规格均不变，TUI 侧无需适配。

### 6. 兼容性总结

| 维度 | 兼容性 | 风险等级 |
|---|---|---|
| 会话持久化 | 新增子会话与通知记录，格式向后兼容 | 低风险 |
| 文件写入 | 既有格式不变，新增子会话转录与通知记录 | 低风险 |
| 接口规格 | 按既有 openapi 对齐（原稿字段有误） | 中风险 |
| 内部逻辑 | 功能兼容；后台/事件/定义能力后置 | 中风险 |
| TUI 影响 | 基本兼容；子会话事件路由需按 §2.3 TODO 确认 | 中风险 |

**整体结论**：本次修订以“复用 v2 会话/运行/工具契约”为核心：子代理成为**子会话**上的独立运行，
任务登记经 `TaskRuntimePort`，工具经 Tool Runtime，恢复接口按既有 openapi 实现。主要风险集中在
子会话资产的新增与治理（列表/导出/删除级联）以及 `fork_session` 当前仍是桩实现，需通过集成测试验证。

---

## 3.1.6.10 配置设计

| 配置项名称 | 类别 | 含义 | 取值范围 | 默认值 | 生效方式 | 影响范围 | 备注 |
|---|---|---|---|---|---|---|---|
| CODEAGENT_MAX_NESTED_AGENT_DEPTH | 环境变量（配额） | 嵌套子代理最大深度 | 有效正整数 | 5 | 启动时读取 | 子代理 | 超限拒绝启动，返回当前深度与上限；非有效正整数回退默认 |
| CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION | 环境变量（配额） | 单会话并发子代理上限 | 有效正整数 | 10 | 启动时读取 | 子代理 | 超限拒绝启动，返回当前运行数与上限；非有效正整数回退默认 |
| CODEAGENT3_DISABLE_BACKGROUND_TASKS | 环境变量（开关） | 整体禁用后台，强制同步 | 布尔 | 关闭 | 启动时读取 | 子代理 | 置位后后台不可用，一律同步；不提示转后台，不执行自动后台 |
| CODEAGENT_MAX_PARALLEL_TOOL_CALLS | 环境变量（配额，**本模块不读**） | 单次并行工具调用上限 | 有效正整数 | 10 | 不在本模块生效（归 `ToolRuntimeService::execution_mode` / 宿主调度） | 工具运行时 | 保留为兼容契约；本模块不读取，读到也无处生效（裁决 6） |

> 以上环境变量名属**兼容契约**：必须保留、可追加、不可改名或改变语义；未配置时使用默认值，不按无上限处理。
> `GateSettings::from_env` 实际读**三个**：`CODEAGENT_MAX_NESTED_AGENT_DEPTH`、
> `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION`、`CODEAGENT3_DISABLE_BACKGROUND_TASKS`（非法值回退默认并记 WARN）；
> `CODEAGENT_MAX_PARALLEL_TOOL_CALLS` **故意不读**——并行度归 `ToolRuntimeService::execution_mode`/宿主调度，
> 读了也无处生效（裁决 6）。该变量仍留在清单里，是有意的取舍，不是遗漏。

### 其他固定阈值（非环境变量配置，编译期/运行期常量）

| 配置项名称 | 类别 | 含义 | 默认值 | 备注 |
|---|---|---|---|---|
| INHERIT_FORK_MAX_TURNS | 常量 | 继承型子代理最大轮次 | 200 | 防止无限循环 |
| SYNC_HINT_MS | 常量 | 同步转后台提示阈值 | 2000ms | 约2秒；界面支持才提示，不强制切换 |
| NOTIFICATION_BUDGET | 常量 | 每轮通知预算 | 5条/32000字符 | 硬上限 200条/160000字符 |
| RESULT_MAX_CHARS | 常量 | 单次通知结果上限 | 8000字符 | 上限 32000；超长截断保留尾部 |

---

## 3.1.6.11 外部依赖

### 1. 依赖总览

子代理子模块依赖以下外部插件/trait（均通过依赖注入，不反向依赖宿主/内核）：

| 依赖模块 | 类型 | 用途 |
|---------|------|------|
| ToolRuntimeService（插件 ID：tool_runtime） | 上游服务 | 工具注册（`ToolCatalog`）与执行（`ToolGateway`）、guard/审批绑定 |
| SessionService（插件 ID：session_management） | 上游服务 | `create_session/open_session/close_session/delete_session/get_session_messages` |
| SessionForkService（插件 ID：session-fork） | 上游服务 | `fork_session`（继承型子代理）、`list_children` |
| AgentRuntimeService（插件 ID：agent_runtime） | 上游服务 | `run_agent/wait_submission/status/list/abort/dispose`；`status` 读取 `interactive`（契约已落地，§5.7） |
| TaskRuntimePort（本仓契约 crate `ports.rs`） | 上游 trait | `is_available` / `register` / `mark_running` / `output_ref` / `progress` / `finish` / `stop`；provider 是 Task 插件（未落地） |
| 事件发布（Cordis `ctx.emit` + bootstrap `EventMapping`） | 上游机制 | task.* 由后台任务插件发布；宿主补 `EventMapping`，见 §2.3 |
| 权限与审批（authorization_and_approval / permission） | 上游服务 | 工具调用审批、会话权限模式，见 §2.2 |
| SubagentCatalogService（插件 ID：subagent_management） | 上游服务 | 代理定义目录 `get/list`；来源/优先级/内置与解析均由它负责（§2.7，已实现） |
| ModelSelector（服务 `codeagent.model.selection`） | 上游服务 | 模型别名 `resolve_role` / 会话 `current`（§2.7） |
| SettingsProvider（插件 ID：configuration_and_feature_flags） | 上游服务 | 配置加载（门控阈值等） |
| WorkspaceProvider（插件 ID：core_primitives） | 上游服务 | 可选隔离（会话工作区） |

### 2. 详细依赖说明

#### 2.1 工具运行时：ToolRuntimeService（插件 ID：tool_runtime，含工具注册与执行）

子代理作为**一个工具**注册到 Tool Runtime，但注册方式是“`ToolCatalog::register` + `ToolDefinition` 内嵌 executor”，不是实现
`ToolExecutor::execute(calls)` 管线。`agent-loop` 的工具阶段由 Loop 统一走
`prepare → execution_mode → invoke`，其中 `invoke` 落到 `Agent` 工具定义自带的执行体，再由它调用
`Subagent::dispatch()`。

**依赖的对外方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|------|------|--------|---------|------|
| `register` | `scope: &ScopeKey`, `definition: ToolDefinition`, `options: ToolRegistrationOptions` | `Result<ToolRegistration, ToolRuntimeError>` | `apply` | 注册四个工具定义（执行体在定义内，无独立执行绑定） |
| `unregister` | `&ToolRegistration` | `Result<bool, ToolRuntimeError>` | defer 第一步 | 先撤注册面，新的调用不再被受理 |
| `drain_registration` | `&ToolRegistration` | `ToolRuntimeFuture<()>` | defer 第二步 | 排空已受理的在途调用（`drain_execution` 只用于 around/delegate 绑定，本插件不用） |
| `schemas` / `lookup` | 查询参数 / `ToolAccessPolicy` | 工具 schema 快照 / `Option<ToolInfo>` | 派发时裁剪子代理工具能力 | 只读查询，不授权 |
| `prepare` | `ToolCall`, `ToolCallContext` | `ToolPreparation`（`Ready(ToolPreparedCall)` / `Finished(result)`） | 每次模型发起工具调用 | 校验名称、参数与策略，产出准备凭据 |
| `execution_mode` | `&ToolPreparedCall` | `Result<ToolExecutionMode, ToolRuntimeError>` | 准备后 | `Parallel` 可与其他调用并发；`Exclusive` 必须独占（`TeamCreate` 用 `Exclusive`） |
| `invoke` | `ToolPreparedCall` | `Arc<ToolInvocationResult>` | 执行 | 真正执行工具；`ToolRuntimeError::Cancelled` 映射为取消 |
| `reject` | `ToolCall`, `ToolCallContext`, `ToolRuntimeError` | `Arc<ToolInvocationResult>` | 拒绝路径 | 统一的结果出口 |
| `register_guard` / `register_before` / `register_after` / `register_ask` / `register_rewrite` | 对应绑定 | 注册回执 | warmup（权限/审批插件注入） | guard 只能拒绝，不能放行；审批走 ask 绑定 |

**权限与身份**：工具调用者身份由 Loop 用 `(agent_context.agent_id, LoopInput.session_id)` 铸造
`TrustedCaller`，白/黑名单来自 `AgentOptions.tool_policy`；子代理每次工具调用都重新走这条链，
父级此前的批准不构成免检依据。

**工具注册时序图——`Agent` 工具注册到 Tool Runtime**：

```mermaid
sequenceDiagram
    participant PL as 插件加载器
    participant SG as 协同插件（apply）
    participant TRT as ToolRuntimeService
    participant REG as 工具注册表

    Note over PL,SG: apply 阶段
    PL->>SG: apply(ctx, config)
    SG->>SG: 构造 ToolDefinition(name="Agent"/"TeamCreate"/"TeamDelete"/"SendMessage")
    SG->>TRT: register(scope, definition, options)
    TRT->>REG: 写入工具定义
    REG-->>TRT: 注册成功
    TRT-->>SG: ToolRegistration（留着给 defer 用）

    Note over PL,SG: 运行时
    Note over TRT: Loop 工具阶段按名 lookup + prepare
    TRT->>SG: invoke → Agent 工具执行体 → Subagent::dispatch()

    Note over PL,SG: 代次清理（一个有序 defer）
    PL->>SG: defer 回调
    SG->>TRT: unregister(&ToolRegistration)
    SG->>TRT: drain_registration(&ToolRegistration)
    TRT->>REG: 移除工具并排空在途调用
```

**工具注册关键点**：

1. **`apply` 注册、defer 注销**：注册回执（`ToolRegistration`）留着给清理用；defer 内先
   `unregister(&ToolRegistration)` 再 `drain_registration(&ToolRegistration)`（不是 `drain_execution`）。
2. **工具定义不含 checkPermissions**：权限在 Tool Runtime 的 guard/审批绑定里裁决；子代理只提供身份与
   `tool_policy`，不实现工具级自检。
3. **管线由 Loop 提供**：`prepare/execution_mode/invoke` 由 agent-runtime 的 Loop 在 ToolExecution 阶段调用，
   子代理不参与“管线 prepare/complete”的实现。
4. **并发语义**：`execution_mode` 决定同批调用能否并行；没有全局“并行工具调用上限”常量，子代理不另设。

#### 2.1.1 任务运行时：Task 服务（已合入设计，实现待落地）

**状态**：任务运行时的权威契约已合入《详细设计-内核-执行与调度-Agent协同与Task插件》
（§2.3.1 Task 生命周期、§2.5 数据模型、§2.6 接口）。部署上是 Task 插件（`agent-task`，服务
`codeagent.execution.task`）与 Collaboration 插件（`agent-collaboration`）两个包；两者当前均未落地。
本仓 `crates/core/plugins/execution-and-scheduling/background-jobs` 只是后台工作监督适配层
（`FileMaintenanceService`/`CredentialJobsService`/`DesktopDeliveryService`/`WorkerSupervisionService`/
`WasiHealthService`/`SchedulerService`），**不含任务登记表**。因此本模块按"端口先接、能力后置"处理。

**子代理侧端口（对 `TaskService` 的子集声明，已交付；见 `crates/core/contracts/agent-coordination-contracts/src/ports.rs`）**：

```rust
/// 子代理与团队只依赖这几个入口；provider 是 Task 插件的 TaskService。
/// 端口是**同步**的：只做台账写入与状态推进，不做执行等待，因此不用 BoxFuture。
pub trait TaskRuntimePort: Send + Sync {
    /// 是否可用；不可用时后台请求降级、fork 拒绝（能力探测，只读）。
    fn is_available(&self) -> bool;
    /// 登记一次任务并占用配额（事务登记 TaskRecord/TaskAttempt/outbox，发 task.started）。
    fn register(&self, registration: TaskRegistration) -> Result<TaskHandle, TaskError>;
    /// 任务真正开始执行时置 Running。
    fn mark_running(&self, handle: &TaskHandle) -> Result<TaskSnapshot, TaskError>;
    /// 该任务尝试的输出引用（后台子代理写进 BackgroundResult.output_path）。
    fn output_ref(&self, handle: &TaskHandle) -> Result<OutputRef, TaskError>;
    /// 每轮工具调用后上报进度 → task.progress。
    fn progress(&self, handle: &TaskHandle, progress: TaskProgress) -> Result<TaskSnapshot, TaskError>;
    /// 终态收敛：固定终态、摘要与用量，结算配额。
    fn finish(&self, handle: &TaskHandle, result: TaskTerminalResult) -> Result<TaskSnapshot, TaskError>;
    /// 请求终止任务（按 CancelOrigin 区分来源）。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskSnapshot, TaskError>;
}
```

> **与设计原稿的差异**：原稿的 `register`/`stop` 带 `AuthorizedContext`，`register` 还带
> `Option<QuotaReservation>`，`finish` 返回 `TerminalReceipt`、`stop` 返回 `StopReceipt`，且**没有**
> `output_ref`。实际端口不带授权上下文（归属由调用方在插件内校验）、配额在 `register` 内部结算
> （`QuotaReservation` 只作为类型保留），推进与结算统一返回 `TaskSnapshot`。
> 实现方当前是 `DisabledTaskRuntime`：`is_available() == false`，其余方法返回 `TaskError::Unavailable`。

**字段与语义**（权威定义在合并设计 §2.5）：

- `TaskRecord { task_id, kind, root_session_id, owner_session_id, parent_session_id, branch_id,
  latest_attempt, description, created_at, retention_policy }`；子代理/队友 `kind = local_agent`。
- `TaskAttempt { status, revision, mode, quota_held, counted_background, lease_owner/epoch,
  cancel_origin, terminal_reason, output_ref, usage, notified_at, 起止时间 }`；
  `status ∈ {Pending, Running, Completed, Failed, Stopped}`（`Stalled` 仅后台化工具）。
- `OutputRef`：内部受控输出引用；对外经适配器投影为 `output_file`。
- 事件 `task.started|progress|notification|subagent_idle` 双路路由 `session_id` + `parent_session_id`；
  并发计数归零由 Task 补发 `task.subagent_idle`。

**当前 provider**：`DisabledTaskRuntime`（`is_available() == false`，其余方法返回
`TaskError::Unavailable`）。

**接线规则（现在就按此实现）**：

| 场景 | 行为 |
|------|------|
| 同步子代理 | 不受影响：`create_session → run_agent → wait_submission` |
| 后台子代理（`run_mode=background`） | `is_available()==false` → **降级同步**（`wait_submission`，`SyncResult{actual_form: Sync}`），不登记任务、不发 `task.*`；可用时 `register` + `mark_running` 后立即返回 `BackgroundResult{task_id, output_path, ..}` |
| 继承型 fork | 不可用 → **拒绝启动**（`AgentCoordinationError::BackgroundUnavailable`），且在 `fork_session` **之前**拒绝，避免产生孤儿会话 |
| 异步恢复（run_agent 后不等待） | 依赖任务运行时 → 一并后置；同步恢复不受影响 |

**输出位置口径（C7 修订）**：权威输出是**子会话转录**；Task 的 `OutputRef` 只作面板与 `TaskOutput` 的
引用入口，子代理不把转录字节 `append` 进任务输出。`BackgroundResult.output_path`（任务输出）与
`SubagentResult.output_path`（子会话转录）是两回事，wire 的 `outputFile` 处要标注。

**TODO（Task 服务落地时）**：

1. 把 `DisabledTaskRuntime` 换成真实 provider，并把上表换成真实方法签名；
2. 接 `TaskEventPublisher`（§2.3）与 bootstrap 的 `EventMapping`；
3. 通知去重/预算按 `finish` 的 CAS 与事件投影标记落地；
4. 异步恢复与父会话通知落盘。

#### 2.2 权限与审批（Tool Runtime guard + 审批插件）

**没有 `PermissionDecision` trait**（旧稿假设不存在）。权限分两层，均由工具/权限插件裁决，
子代理只提供身份与工具策略：

| 权限层 | 在哪 | 谁提供决策 | 做什么 |
|------|------|-----------|--------|
| 父级调 subagent 这一次 | Tool Runtime `prepare` → guard/审批 | `authorization_and_approval` 注册的 guard/ask 绑定 + `permission` 服务 | 校验这次工具调用是否放行；subagent 不声明权限规则 |
| 子代理内部每次工具调用 | agent_runtime 的 Loop（ToolExecution 阶段） | Tool Runtime guard/审批链 | Loop 用 `(子代理 agent_id, 子会话 id)` 铸造 `TrustedCaller`，白/黑名单来自 `AgentOptions.tool_policy` |

**关键结论**：

1. **后台无界面 = ask 绑定无应答方 → 拒绝**。不引入"自动决策钩子"，不得默认放行。
2. **父级已批准不复用**：子代理每次调用都以自己的身份重新走 guard/审批。
3. **权限模式**：通过 `create_session` 的 `permission_mode` 设到子会话；枚举与 `permission` 插件的
   `builtin_mode_label` 一致：`default / acceptEdits / plan / auto / bypassPermissions / dontAsk`。
   定义里声明了 `permissionMode` 时优先，未声明继承父会话模式。
4. **审批服务**：`permission` 提供会话模式查询/切换（`codeagent.permission.session_mode[.query]`），
   审批请求/回复由 `authorization_and_approval` 与 `permission-approval` 承担；子代理不直接调用审批 API。
5. **恢复后仍逐次判定**：恢复只是新的 `run_agent`，工具调用照常走 guard/审批。

**TODO**：逐档核对 6 个模式在 `permission` 实现里的语义（尤其 `bypassPermissions`/`dontAsk` 在后台会话的可用性）；
确定"父会话模式 → 子会话模式"的继承规则是否需要写进 `CreateSessionParams`。

#### 2.3 事件发布（预留，A3）

**状态**：`task.*` 由后台任务插件（§2.1.1）发布，子代理不再自己定义 EventBus/TaskEventPublisher；
子代理只在 `start/finish_task/report_progress/stop` 处调用任务插件。同步子代理不登记任务，因此不产生 `task.*`。

宿主仍需在 bootstrap 注册 4 个 `EventMapping`（参考 `message.part.delta` 的映射写法
`bootstrap/src/service/startup.rs:1735-1762`），事件才会出现在 SSE。


**TODO（落地时）**：

1. 按 `core-wire/src/events/task/mod.rs` 的 DTO 校正字段（当前 §3.2 的字段表是草案）。
2. 补 `EventMapping`，并决定子会话的 `message.part.*` 是否转发到父会话流（当前 SSE 按 sessionID 路由，
   子会话增量不会进入父会话流；建议只转发 task.* 摘要）。
3. `task.subagent_idle` 与 `session.idle.runningSubagents` 统一为一种空闲语义。
4. 恢复不再有"复用原编号/isRecovery"概念（`run_agent` 每次生成新的 submission/run）。

#### 2.4 SettingsProvider（配置管理，插件 ID：configuration_and_feature_flags）

**依赖的接口方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `get_settings` | cwd: &Path | `Settings`（含门控阈值/容量参数/开关） | warmup 时加载门控阈值/容量参数/开关 | 读取配置 |
| `get_settings_file_path` | source: Source, cwd: &Path | `PathBuf`（配置文件路径） | 代理定义写盘时 | 解析配置文件路径 |
| `write_settings` | cwd: &Path, settings: Settings | `Result<()>` | 代理定义写盘时 | 持久化配置 |
| `get_data_dir` | cwd: &Path, kind: DataDirKind | `PathBuf`（数据目录路径） | 子代理会话记录目录定位 | 解析数据目录路径 |
| 维度 | 说明 |
|------|------|
| 调用时机 | warmup 时加载配置；代理定义写盘时持久化 |
| 数据流向 | `get_settings`/`get_data_dir` 注入路径 → 子代理读写配置 |

**子代理场景下的调用说明**：

| 场景 | 调用的方法 | 说明 |
|------|---------|------|
| 派发阶段 | `get_settings` | 读取门控阈值（CODEAGENT_MAX_NESTED_AGENT_DEPTH=5 / CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION=10 / CODEAGENT3_DISABLE_BACKGROUND_TASKS） |
| 派发阶段 | `get_data_dir` | 定位子代理会话目录（子会话转录存储位置） |
| 恢复阶段 | `get_data_dir` | 定位子会话目录，读取子会话转录重建上下文 |

> 注：代理定义的发现/解析/同名裁决由 `subagent_management` 的 catalog 负责（见 §2.7），不由 SettingsProvider 负责；定义文件的读写在 catalog 内部完成。

#### 2.5 SessionService / SessionForkService（会话与会话分叉，插件 ID：session_management / session-fork）

子代理的**身份与上下文都来自会话**：普通子代理 `create_session` 时显式指定 `session_id = agent_id`
并挂到父会话下；继承型 fork 用 `fork_session` 从父 agent 的会话分叉，返回的新会话 ID 即子代理 ID。
因此本模块消费的是会话的创建、分叉、查询与转录读取，而不是旧的 `register_cleanup/get_session`。

**依赖的接口方法**（服务槽 `codeagent.context.session` / `codeagent.context.session-fork`）：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `create_session` | `CreateSessionParams`（`session_id`、`parent_session_id`、`cwd`、`agent`、`permission_mode`、`model`、`workspace_id`、`params` 等） | `Result<SessionHandle, SessionError>` | 普通子代理派发前 | `session_id` 传 `agent_id`（UUID），`parent_session_id` 传父会话；返回 `SessionHandle{context, generation}` |
| `open_session` | `session_id`、`cwd?` | `Result<SessionHandle, SessionError>` | 恢复/续命 | 恢复不是新建；转录不存在返回 `NotFound` |
| `close_session` | `session_id` | `Result<CloseReport, SessionError>` | 子代理收尾 | 租约归零才 dispose；失败返回 `CloseIncomplete` 并附报告 |
| `delete_session` | `session_id` | `Result<(), SessionError>` | 显式清理 | 关会话 + 删元数据 + 删转录；父会话删除**不自动**级联子会话 |
| `get_session_messages` | `session_id`、`revision?` | `Result<MessageView, SessionError>` | 恢复重建 | 读取会话消息视图（子代理自己的会话转录） |
| `fork_session` | 源 `session_id`（= 父 agent_id）、`at_anchor?`、`custom_title?`、`full?` | `Result<SessionId, ForkError>` | 继承型 fork 派发前 | 复制可达消息并重写身份；返回新会话 ID（即 fork 子代理 ID） |
| `list_children` | `parent_session_id` | `Result<Vec<SessionResponse>, ForkError>` | 列表/回收/恢复扫描 | 返回 fork 会话与子 agent 会话（`parent_id == session_id`） |

**关键约束**

1. 会话 ID 必须是 36 位 UUID 形状；`session_id = agent_id` 要求 agent ID 生成器产出 UUID，
   且 `agent_id != parent_agent_id`（Runtime 对 `parent_agent_id == agent_id` 直接 `InvalidInput`）。
2. `create_session` 遇到已存在的 `session_id` 返回 `AlreadyExists`；派发层需先查重或重新生成。
3. 子会话默认不进入导出（`CODEAGENT3_EXPORT_SUBAGENTS` 控制，当前未实现），会话列表/统计需按
   `parent_id` 标注或过滤，避免把子代理会话当成用户会话。
4. 父会话删除/关闭时，子会话不会自动清理：由子代理插件经 `list_children` 找到子会话并逐个
   `delete_session`，失败按“保留并记 WARN、不阻塞父级”处理。
5. 当前 `fork_session` 在 session-management 是桩实现（返回 “session forking is not implemented”），
   继承型 fork 的交付依赖该能力先落地；文档中应作为前置依赖列出，而不是默认可用。

#### 2.6 WorkspaceProvider（工作区管理，插件 ID：core_primitives）

> **实现状态：⛔ 未落地（隔离工作副本，实现设计 N6）。** 本轮继承型执行**不创建**临时 worktree：
> `InheritedResult.workspace_path` 与 `workspace_branch` 恒为 `None`，不得据此认为隔离已经生效；
> 插件也不把 `WorkspaceProvider` 列为上游依赖（`inject` 里没有它）。本节保留设计原文，供后续接入。

**依赖的接口方法**：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|---------|------|--------|---------|------|
| `create_worktree` | cwd: &Path, branch: Option<&str> | `Worktree`（临时工作区，含路径与分支信息） | 继承型子代理创建临时工作区时 | 创建临时工作区 |
| `remove_worktree` | worktree: &Worktree, force: bool | `Result<()>`（有未提交变更且 force=false 时返回 Err） | 任务结束清理时（无变更则清理） | 删除工作区 |
| `has_changes` | worktree: &Worktree | `bool`（true=有未提交变更，保留；false=无变更，可清理） | 任务结束时决定保留或清理 | 检查工作区变更 |
| `get_worktree_path` | worktree: &Worktree | `PathBuf`（临时工作区路径） | 子代理工作目录指向临时工作区时 | 获取工作区路径 |
| 维度 | 说明 |
|------|------|
| 调用时机 | 继承型子代理创建临时工作区时 `create_worktree`；任务结束时 `has_changes` 判断保留或 `remove_worktree` 清理 |
| 数据流向 | cwd → `create_worktree` → 临时工作区；有变更保留并返回路径，无变更清理 |

**子代理场景下的调用说明**：

| 场景 | 调用的方法 | 说明 |
|------|---------|------|
| 派发阶段（继承型fork） | `create_worktree` | 创建临时工作区（继承型默认隔离，创建失败则任务失败，不回退主工作区） |
| 派发阶段（继承型fork） | `get_worktree_path` | 子代理工作目录指向临时工作区 |
| 派发阶段（同步/后台，可选隔离） | `create_worktree` | 调用时要求隔离才创建临时工作区（非继承型默认不隔离） |
| 终态阶段（继承型fork） | `has_changes` | 检查临时工作区是否有未提交变更 |
| 终态阶段（有变更） | 保留并返回路径与分支信息 | 不删除，提示父级合并 |
| 终态阶段（无变更） | `remove_worktree` | 清理临时工作区 |
| 终态阶段（清理失败仍有未提交变更） | 保留，不删除 | 不删除有未提交变更的目录 |
| 恢复阶段 | `get_worktree_path` | 恢复续跑时沿用原临时工作区路径 |

#### 2.7 subagent-management（子代理定义目录，插件 ID：subagent_management）

**归属**：代理定义的发现、解析、同名裁决、内置定义和写盘全部由 `subagent_management` 提供
（`tools-and-extensions` 域），对外发布 `SubagentCatalogService`（服务 `codeagent.subagent.catalog`）。
子代理派发层是**纯消费者**：`catalog.get(agent_type)` / `catalog.list()`；不再有 activeAgents 快照注入，
也不在本模块缓存定义（文件来源每次查询重新扫描）。

**已实现的事实**：

- **来源与优先级**：`Builtin > Plugin > Project > User`；同一来源内 `priority()` 降序、再按注册顺序。
- **目录**：项目级 `<cwd>/.cac/agents`、用户级 `~/.cac/agents`；只读直接存放的 `.md`，frontmatter 的 `name`
  是标识，正文是 `system_prompt`；子目录、其它扩展名、符号链接忽略；非法/超限定义跳过并记 WARN。
- **内置**：`general-purpose`/`Explore`/`Plan` 始终提供；`statusline-setup`/`codeagent-guide` 仅非 SDK 入口；
  `verification` 由特性开关控制。只读内置在 `disallowed_tools` 里屏蔽 `Agent/Edit/Write/NotebookEdit` 等。
- **定义结构**：`AgentDefinition{ name, description, source, path(仅展示), system_prompt, config }`；
  `AgentConfig` 字段见 §3.7。
- **写入**：`create/update/remove` 只作用于 Project/User 目录；`register_provider` 供插件来源接入；派发不使用写接口。
- **HTTP**：宿主已提供 `/api/v1|v2/agent`、`/api/v2/agent/{id}/detail`、create/update/delete（定义管理，不是派发入口）。
- **错误**：`AgentCatalogError{NotFound,Invalid,Conflict,Unsupported,Unavailable}`；派发时 `NotFound → AgentTypeNotFound`，
  `Invalid/Unavailable → 内部/不可用错误`。

**派发时的使用规则**：

1. **mode 过滤**：只接受 `AgentMode::Subagent` 与 `All`；`Primary` 专属定义拒绝（`AgentModeNotSubagent`），
   不回退到通用代理。
2. **工具**：`tools` 是白名单（`None`=继承全部），`disallowed_tools` 是排除项 → 映射为
   `ToolPolicy{allow=config.tools, deny=config.disallowed_tools}`（deny 同时包含内置定义的排除项）。
3. **模型（本轮三类取值 + effort）**：
   - `inherit` → 父 agent 的 `ModelRef`（`ModelSelector.current(父会话, scope)`；缺失回退 `SessionResponse.model`）。
   - `provider/model` → 按 `/` 拆成 provider + model，直接构造 `ModelRef`。
   - 具体模型 ID（无 `/`）→ `ModelRef{provider_id: 空, model_id}`；需要 agent-runtime 契约允许 provider 为空，
     Loop 转成 `ModelTargetOptions{route: None, model_id: Some(..)}`（model-access 已支持 model_id 单独提供，
     要求作用域内唯一）。
   - **角色别名 `smallModel`/`mainModel`/`deepModel` 暂不支持**：显式返回
     `AgentCoordinationError::UnsupportedModelAlias { alias }`，不静默丢配置、也不回退 `inherit`。
     落地前置是 `ModelSelector.resolve_role` 与 `SessionModelChoice → ModelRef` 转换（实现设计 N9）。
   - **scope（可选参数，先保留）**：`current` 的 `TurnAdmissionScope` 可传可不传；
     传了用 `Owner`，不传等价 `Launcher`（无 owner 过滤）。多 owner 部署前需补 session 级解析或宿主传 owner。


   - 时序：`create_session`（子会话）→ 解析模型 → `run_agent(AgentOptions.model)`。
4. **effort** 映射为 `ModelRef.reasoning_effort`；**max_turns** 映射到 `RunAgentRequest.loop_limits.max_turns`
   （契约变更，见 §11.2.8；`loop_limits` 本轮未落地，见 §3.1.6.12）；fork 未声明时默认 200；`max_turns = 0` 视为非法，拒绝派发。


5. **permission_mode**：`None` = 继承父会话；`Default` 是显式 default；映射到 `create_session.permission_mode`。
6. **initial_prompt** 只用于 `AgentMode::Primary` 的主会话，子代理忽略。
7. **系统提示**：`definition.system_prompt` 由派发层写入 `AgentOptions.system_prompt` 带下去；系统提示的组装归上下文插件（context-prompt）。当前生产装配优先使用 ContextService 快照，`AgentOptions.system_prompt` 需要上下文插件消费——这是上游接入项，不是本模块的阻塞。
8. **skills / mcp_servers / hooks** 已解析但执行侧未接入（技能预加载、MCP 就绪检查、hook 注册），列为 TODO。
9. **path** 是展示用字符串（已统一正斜杠），不能当文件路径使用；文件读写在 catalog 内部完成。
10. **派发工具名**：统一为 `Agent`（与内置只读定义的 `disallowed_tools` 一致）；本文其它处的“子代理/subagent”是概念，不是工具名。


#### 2.8 agent_runtime（智能体运行时，插件 ID：agent_runtime）

子代理执行层把“一次运行”委托给 `AgentRuntimeService`：Runtime 按会话维护 Agent 实例、输入队列与
Run 生命周期，并驱动 Loop 的三阶段（上下文装配 → 模型请求 → 工具执行）。子代理**不再自建运行循环**，
也不持有 `RunContext/RunResult` 之类的自造类型。

**依赖的接口方法**（`AgentRuntimeApi`，服务槽 `agent_runtime`）：

| 方法 | 入参 | 返回值 | 调用时机 | 说明 |
|------|------|--------|---------|------|
| `run_agent` | `RunAgentRequest { session_id, prompt, agent_options }` | `Result<RunAgentReceipt, AgentError>`（含 `submission_id`、`instance_id`、`Started{run_id}`/`Queued{position}`） | 派发后、执行前 | 受理一次输入；排队输入在出队时才分配 `RunId` |
| `wait_submission` | `session_id: &SessionId, submission_id: &SubmissionId` | `Result<SubmissionReport, AgentError>` | 同步子代理、恢复同步分支 | 等待终态；超时由调用方在 Future 外处理 |
| `status` | `session_id: &SessionId` | `Result<AgentSnapshot, AgentError>` | 查询进度 | 只含身份与忙闲状态（idle/busy/requires_action + loop_status），不含用量 |
| `list` | 无 | `Result<Vec<AgentSnapshot>, AgentError>` | 面板/诊断 | 列出全部已发布实例 |
| `abort` | `session_id: &SessionId` | `Result<AbortReceipt, AgentError>`（`Accepted/AlreadyInterrupting/NotRunning/StaleRun`） | 终止子代理 | 只中断活动 Run；排队输入不受影响 |
| `dispose` | `session_id: &SessionId` | `Result<(), AgentError>` | 子代理终态收尾 | 结算排队输入、移除实例；不卸载、不删除会话 |
| `shutdown` | `mode: ShutdownMode` | `Result<(), AgentError>` | 宿主代次退役 | 由 Runtime 自己在代次清理时调用，子代理不调用 |
| `lifecycle` | 无 | `RuntimeLifecycle`（`Open/Closing/Closed`） | 诊断 | 全局受理门禁状态 |

> **契约（C1，已落地）**：`RunAgentRequest` 增加 `interactive: Option<bool>`（`None` 按 `true` 解析），
> 受理时冻结到 `AgentContext`，并在 `AgentSnapshot` 暴露；`status(session_id)` 可直接查询。详见 §5.7。

**关键约束**

1. **实例复用一致性**：同一 `session_id` 再次 `run_agent` 时，`AgentOptions` 必须与首次受理逐字段相等
   （含 `agent_id/parent_agent_id/agent_name/agent_type/system_prompt/extras/tool_policy/model/source`）
   否则返回 `AgentOptionsConflict`。子代理复用“续命”时必须沿用首次派发的配置快照。
2. **模型**：`AgentOptions.model = None` 表示“不提交模型目标，由模型服务按会话选择或部署默认解析”，
   不是继承父级；父会话模型来源是 `SessionService.get_session(parent_session_id).model{providerID,id,variant}`。
   定义 `model` 为 `"provider/model"` 时按 `/` 切分；`"inherit"` 或裸标识按“未声明”处理（§2.7）。


3. **per-run 预算（契约变更，C-3）**：`RunAgentRequest` 增加 `loop_limits: Option<LoopLimits>`，
   Runtime 透传到 `LoopInput`；Loop 以 `input.loop_limits` 覆盖引擎默认
   （`LoopLimits{max_turns,max_tokens,max_tool_calls,max_continuations}`）。队列中每条输入携带自己的预算。
   子代理把定义 `max_turns` 映射到 `loop_limits.max_turns`；fork 未声明默认 200；`0` 拒绝。
   该字段需在 agent-runtime-contracts + Runtime worker 落地。


4. **终止与清理**：`abort` 只影响活动 Run；`dispose` 才把排队输入结算为 `NotProcessed(Closing)`。
   Runtime 不自动回收实例，子代理终态后必须显式 `dispose(subagent_session_id)`。
5. **报告保留**：`outcome_retention`（默认 3600s）/`outcome_capacity`（默认 1024）之后报 `ReportExpired`；
   通知与结果读取要在保留期内完成。
6. **错误映射**：`AgentError` 变体（`NotFound/RuntimeClosed/InstanceLimit/QueueFull/AgentOptionsConflict/
   CreationTimeout/StaleInstance/ReportExpired/InstanceFaulted/...`）到 `AgentCoordinationError` 的映射见 §3.1.6.9。

### 3. 上游依赖方法返回值引用的数据结构

> 以下数据结构为**本模块消费的上游 trait 类型**——权威定义在上游插件文档，本小节只定义本模块消费的字段视图。`AgentDefinition` 由 `subagent_management` 提供（见 §3.7），本模块不重复定义；`SubagentStatus`/`SubagentForm`/`DispatchInput`/`DispatchResult` 等自有类型亦不重复。

#### 3.1 ToolRuntimeService 相关（来自 tool_execution 插件）

> v2 没有 `ToolExecutor::execute(calls)` 管线，也没有 `ToolDefinition.check_permissions`。
> 工具通过 `ToolRuntimeService`（同时实现 `ToolCatalog` 与 `ToolGateway`）注册与执行，
> 权限由 `ToolAccessPolicy/TrustedCaller` 与 guard/审批绑定裁决。

```rust
/// 服务槽：ToolRuntimeService，Service::NAME = "codeagent.tool.runtime"

/// —— ToolCatalog：注册与查询 ——
pub trait ToolCatalog {
    fn register(&self, scope: &ScopeKey, definition: ToolDefinition, options: ToolRegistrationOptions)
        -> Result<ToolRegistration, ToolRuntimeError>;
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError>;
    fn schemas(&self, query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError>;
    fn lookup(&self, name: &ToolName, access: &ToolAccessPolicy) -> Result<Option<ToolInfo>, ToolRuntimeError>;
}

pub struct ToolDefinition {
    pub name: ToolName,                 // 工具名（注册表键），子代理工具名 "Agent"
    pub description: String,
    pub input_schema: Value,
    pub effect: ToolEffect,             // ReadOnly | Mutating（注册元数据，不是权限判定）
    // 其余字段见契约；工具定义不含 checkPermissions
}

/// —— ToolGateway：准备与执行（两步式，凭据不可伪造）——
pub trait ToolGateway {
    fn prepare<'a>(&'a self, call: ToolCall, context: ToolCallContext) -> ToolPreparationFuture<'a>;
    fn execution_mode(&self, prepared: &ToolPreparedCall) -> Result<ToolExecutionMode, ToolRuntimeError>;
    fn invoke<'a>(&'a self, prepared: ToolPreparedCall) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>>;
    fn reject<'a>(&'a self, call: ToolCall, context: ToolCallContext, error: ToolRuntimeError)
        -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>>;
}

pub struct ToolCall { pub call_id: ToolCallId, pub name: ToolName, pub arguments: Value }
pub struct ToolCallContext { /* CallContext + ToolAccessPolicy */ }
pub enum ToolPreparation { Ready(ToolPreparedCall), Finished(Arc<ToolInvocationResult>) }
pub enum ToolExecutionMode { Parallel, Exclusive }
pub enum ToolRuntimeError { Cancelled, Timeout, Execution { .. }, Unavailable, /* ... */ }

pub struct ToolInvocationResult { /* call, caller, effective_arguments, registration, outcome, execution, ... */ }
pub enum ToolOutcome { Completed(ToolOutput), Denied { reason: String, .. } }

/// —— 权限对象 ——
pub struct ToolAuthority;
impl ToolAuthority {
    pub fn caller(&self, agent: AgentId, session: SessionId, capabilities: Vec<ToolCapability>)
        -> Result<TrustedCaller, ToolAccessError>;
    pub fn root_scope(&self) -> ScopeKey;
    pub fn child_scope(&self, parent: &ScopeKey) -> Result<ScopeKey, ToolAccessError>;
}

impl ToolAccessPolicy {
    pub fn new(caller: TrustedCaller, scope: ScopeKey, allow: Option<BTreeSet<ToolName>>,
               disallow: BTreeSet<ToolName>) -> Result<Self, ToolAccessError>;
    pub fn permits_name(&self, name: &ToolName) -> bool;
}

/// —— 绑定：注册在 ToolRuntimeService 上，不在工具定义里 ——
/// guard（只可拒绝）/ before / after / rewrite / ask；工具定义自带执行体
pub struct ToolGuardBinding { /* ... */ }

/// —— 任务登记相关（经 `TaskRuntimePort`，见 §11.2.1.1）——
pub struct TaskEntry { pub task_id: TaskId, pub output_path: PathBuf }
pub type TaskId = String;
pub enum TaskStatus { Pending, Running, Stalled, Completed, Failed, Stopped }
```

**说明**

1. 子代理工具注册 = 一次 `register(scope, ToolDefinition, options)`，执行体写在 `ToolDefinition` 内；
   不是"工具类实现 execute() 方法"，也没有独立的执行绑定（`register_execution`）。
2. 工具调用执行时，Loop 用 `(agent_context.agent_id, LoopInput.session_id)` 铸造 `TrustedCaller`，
   再用 `AgentOptions.tool_policy` 构造 `ToolAccessPolicy`；父级已批准不构成子代理工具调用的免检依据。
3. `ToolPreparedCall` 是进程内准备凭据，只可由 `prepare` 产生；不要把 `ToolInvocationResult` 当权限凭据。

> **旧稿说明（A5）**：以下类型视图是旧权限模型的草案，已被 §2.2 取代。实际契约是
> `permission`/`authorization_and_approval` 服务 + Tool Runtime 的 guard/ask 绑定；本小节在落地时删除或改写。

#### 3.2 PermissionDecision 相关（来自 authorization_and_approval 插件）

```rust
/// 权限决策结果（来自 authorization_and_approval）
/// check 返回
pub enum Decision {
    /// 允许执行
    Allow,
    /// 拒绝执行
    Deny,
    /// 需询问用户（经审批链路回流）
    Ask,
    /// 取消（如执行单元已中止时拒绝，team 判定链③已中止检查映射此态）
    Cancel,
    /// 透传（无规则命中，交由下一步判定）
    Passthrough,
}

/// 权限询问记录（来自 authorization_and_approval）
/// create_request 返回
pub struct Permission {
    /// 询问标识
    pub request_id: String,
    /// 状态（pending/replied）
    pub status: String,
    /// 询问类型（tool/plan/sandbox 等）
    pub kind: String,
}

/// 权限询问请求（来自 authorization_and_approval）
/// create_request 入参
pub struct PermissionRequest {
    /// 工具名
    pub tool_name: String,
    /// 工具输入
    pub input: Value,
    /// 上下文
    pub context: ToolContext,
}

/// 权限回复（来自 authorization_and_approval）
/// reply 入参
pub struct Reply {
    /// 回复类型（once=本次允许 / always=始终允许写规则 / reject=拒绝）
    pub reply_type: String,
    /// 附加消息
    pub message: Option<String>,
}

/// 权限模式（来自 authorization_and_approval）
/// is_mode_available 入参
pub type Mode = String;
```

> **旧稿说明（A3）**：v2 没有 EventBus 服务，事件经 `ctx.emit` 发布；以下 Event 类型视图仅保留
> 作为"预留事件"的字段参考，落地时以 `core-wire` DTO 为准（见 §2.3/§3.2）。

#### 3.3 事件视图（旧稿保留；v2 以 `core-wire` 为准，无 EventBus 服务）

```rust
/// 事件（来自 core_primitives）
/// publish 入参
pub struct Event {
    /// 事件类型（task.started/task.progress/task.notification/task.subagent_idle/message.part.delta/session.created/session.destroyed）
    pub event_type: String,
    /// 事件负载（JSON）
    pub payload: Value,
}

/// 订阅句柄（来自 core_primitives）
/// subscribe 返回 / unsubscribe 入参
pub struct Subscription {
    /// 订阅的事件类型
    pub event_type: String,
    /// 订阅标识（取消订阅时用）
    pub subscription_id: u64,
}

/// 事件处理器（来自 core_primitives）
/// subscribe 入参
pub type Handler = Arc<dyn Fn(&Event) + Send + Sync>;
```

#### 3.4 SettingsProvider 相关（来自 configuration_and_feature_flags 插件）

```rust
/// 配置（来自 configuration_and_feature_flags）
/// get_settings 返回
pub struct Settings {
    /// 嵌套深度上限（默认 5，CODEAGENT_MAX_NESTED_AGENT_DEPTH）
    pub max_nested_agent_depth: u32,
    /// 会话并发子代理上限（默认 10，CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION）
    pub max_running_subagents_per_session: u32,
    /// 单次并行工具调用上限（默认 10，CODEAGENT_MAX_PARALLEL_TOOL_CALLS）
    pub max_parallel_tool_calls: u32,
    /// 是否禁用后台任务（CODEAGENT3_DISABLE_BACKGROUND_TASKS）
    pub disable_background_tasks: bool,
}

/// 配置来源（来自 configuration_and_feature_flags）
/// get_settings_file_path 入参
pub enum Source {
    /// 用户级配置
    User,
    /// 项目级配置
    Project,
    /// 本地级配置
    Local,
}

/// 数据目录类型（来自 configuration_and_feature_flags）
/// get_data_dir 入参
pub enum DataDirKind {
    /// 会话记录目录（子会话转录存储位置）
    SessionRecords,
    /// 代理定义目录
    AgentDefinitions,
}
```

#### 3.5 会话与会话分叉相关（来自 session / session-fork 插件）

> 子代理的“会话”就是 Runtime 的调度单位，也是**子代理标识的来源**：普通子代理用
> `create_session` 指定 `session_id = agent_id`；继承型 fork 用 `fork_session` 返回的新会话 ID
> 作为 `agent_id`。详见 §3.1.6.1 第 6 条与 §3.1.6.3 第 6 节。

```rust
/// 服务槽：SessionService，Service::NAME = "codeagent.context.session"
/// 创建会话（同步注册 + 异步初始化）
pub struct CreateSessionParams {
    pub session_id: Option<SessionId>,        // 显式指定；普通子代理传 agent_id（必须是合法 UUID）
    pub cwd: Option<PathBuf>,
    pub workspace_id: Option<WorkspaceId>,
    pub parent_session_id: Option<SessionId>, // 父会话；普通子代理必填
    pub agent: Option<String>,                // 代理名/类型标签，原样进入 session/created
    pub model: Option<String>,
    pub permission: Option<Value>,
    pub permission_mode: Option<PermissionMode>,
    pub set_current_as_parent: bool,
    pub dispose_session_id: Option<SessionId>,// 创建前销毁旧会话（切换场景）
    pub additional_directories: Vec<PathBuf>,
    pub disable_persistence: bool,
    pub params: BTreeMap<String, Value>,      // 原样进入 session/created，会话插件不解释
}

/// create_session 返回
pub struct SessionHandle {
    pub context: SessionContext,             // { session_id, cwd, original_cwd, session_project_dir, parent_session_id }
    pub generation: u64,
}

/// 其他常用方法
pub trait SessionApi {
    fn create_session(&self, params: CreateSessionParams) -> BoxFuture<'_, Result<SessionHandle, SessionError>>;
    fn open_session<'a>(&'a self, session_id: &'a SessionId, cwd: Option<PathBuf>) -> BoxFuture<'a, Result<SessionHandle, SessionError>>;
    fn close_session<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<CloseReport, SessionError>>;
    fn delete_session<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<(), SessionError>>;
    fn get_session_messages(&self, session_id: &SessionId, revision: Option<&MessageRevision>) -> Result<MessageView, SessionError>;
}

pub enum SessionError {
    InvalidInput(String), AlreadyExists, NotFound,
    StaleRevision { expected: MessageRevision, actual: MessageRevision },
    PersistenceDisabled, PersistenceFenced, FileAlreadyExists(PathBuf),
    Transcript(TranscriptError), CloseIncomplete(CloseReport), Internal(String),
}

/// 服务槽：SessionForkService，Service::NAME = "codeagent.context.session-fork"
/// 从源会话分叉：流式复制可达消息并重写身份，返回新会话 ID（已同步注册，可立即使用）
pub trait SessionForkApi: Send + Sync {
    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,            // 被分叉的源会话；子代理场景传父 agent 的 session_id（=父 agent_id）
        at_anchor: Option<MessageAnchor>,     // None：在最新消息处分叉
        custom_title: Option<String>,
        full: Option<bool>,                   // true：保留完整消息链；None/false：只复制可达消息
    ) -> BoxFuture<'a, Result<SessionId, ForkError>>;

    fn list_children<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>>;
}

pub enum ForkError { SessionNotFound, AnchorNotFound, InvalidInput(String), Persistence(String) }
```

**约束**

1. **会话 ID 必须是 36 位 UUID 形状**（8-4-4-4-12 hex，大小写不敏感），否则转录布局与 `create_session` 校验拒绝；
   因此“`agent_id` 即子会话 ID”要求 `agent_id` 生成器直接产出 UUID。
2. `create_session` 显式 `session_id` 已存在时返回 `SessionError::AlreadyExists`；子代理需先查重或重新生成。
3. `list_children(parent_session_id)` 同时返回 fork 会话与子 agent 会话，可作为子代理列表/回收的权威来源。
4. 当前 `fork_session` 与 `session-worktree` 在 session-management 中是**桩实现**（返回 “not implemented”），
   继承型 fork 的落地依赖该能力先实现，见 §3.1.6.3 第 6 节的前置依赖说明。

#### 3.6 WorkspaceProvider 相关（来自 core_primitives 插件）

```rust
/// 临时工作区（来自 core_primitives）
/// create_worktree 返回
pub struct Worktree {
    /// 临时工作区路径
    pub path: PathBuf,
    /// 分支信息（有变更时保留并返回，父级决定是否合并）
    pub branch: Option<String>,
}
```

#### 3.7 subagent-management 相关（来自 subagent-management-contracts）

```rust
/// 服务槽：SubagentCatalogService，Service::NAME = "codeagent.subagent.catalog"
pub struct AgentDefinition {
    pub name: String,
    pub description: String,
    pub source: AgentSource,
    pub path: String,              // 仅展示用，不能作为文件路径
    pub system_prompt: String,     // frontmatter 之后的正文
    pub config: AgentConfig,
}

pub struct AgentConfig {
    pub mode: AgentMode,                    // 默认 Subagent
    pub tools: Option<Vec<String>>,         // None = 继承全部
    pub disallowed_tools: Vec<String>,      // 排除项，覆盖白名单
    pub model: Option<String>,              // "inherit" 或 "provider/model"
    pub effort: Option<AgentEffort>,
    pub max_turns: Option<u32>,
    pub memory: Option<AgentMemory>,
    pub permission_mode: Option<AgentPermissionMode>, // None = 继承父会话
    pub skills: Vec<String>,
    pub mcp_servers: Vec<AgentMcpServer>,   // Named / Inline
    pub hooks: BTreeMap<String, serde_json::Value>,
    pub background: bool,
    pub isolation: Option<AgentIsolation>,  // 目前只有 Worktree
    pub color: Option<String>,
    pub initial_prompt: Option<String>,     // 仅 Primary 模式使用
}

pub enum AgentSource { Builtin, Plugin, Project, User }
pub enum AgentMode { Subagent, Primary, All }
pub enum AgentPermissionMode { Default, Plan, AcceptEdits, DontAsk, BypassPermissions, Auto }
pub enum AgentIsolation { Worktree }
pub enum AgentEffort { Low, Medium, High, Max, Xhigh, Level(u32) }
pub enum AgentMemory { User, Project, Local }
pub enum AgentMcpServer { Named(String), Inline(BTreeMap<String, serde_json::Value>) }

pub struct AgentFields {          // create/update 入参，None=不写入
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub tools: Option<Vec<String>>,
    pub model: Option<String>,
    pub color: Option<String>,
}

pub enum AgentCatalogError {
    NotFound(String), Invalid(String, String), Conflict(String),
    Unsupported(String), Unavailable(String),
}

// 目录服务：list/get/create/update/remove/register_provider
```


#### 3.8 agent_runtime 相关（来自 agent_runtime 插件）

> v2 的 Runtime 以 **会话** 为调度单位：一个 `SessionId` 对应一个 Agent 实例与一条 FIFO 输入队列；
> 没有 `RunContext/RunResult/RunBudget/RunId` 入参，也没有 `create_run/cancel_run/get_run_state`。
> 以下类型全部来自 `agent-runtime-contracts`，本模块只消费、不重复定义。

```rust
/// 服务槽：AgentRuntimeService，Service::NAME = "agent_runtime"
/// 提交输入
pub struct RunAgentRequest {
    pub session_id: SessionId,
    pub prompt: Prompt,                 // { text: String, parts: Vec<PromptPart> }，v2 Loop 只消费 text
    pub agent_options: AgentOptions,
    pub steer: Option<bool>,            // 插队语义；None 由 Runtime 取缺省
    pub interactive: Option<bool>,      // None/Some(true)=交互式；Some(false)=CLI/headless（§5.7）
    pub loop_limits: Option<LoopLimits>, // 本次 Run 的预算；None = 引擎默认（契约变更）
}


/// 实例配置（同一会话复用实例时要求逐字段相等，否则 AgentOptionsConflict）
pub struct AgentOptions {
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,   // 子代理必填；不得等于 agent_id
    pub agent_name: String,
    pub agent_type: String,                 // 自由标签，Runtime 不解释
    pub system_prompt: String,              // ContextService 存在时由 prompt 插件接管，本字段兜底
    pub extras: AgentExtras,                // BTreeMap<String, Value>，键带命名空间前缀
    pub tool_policy: Option<ToolPolicy>,    // allow: Option<Vec<String>> + deny: Vec<String>
    pub model: Option<ModelRef>,            // provider 可为空（具体模型 ID 由模型服务按作用域解析）；None = 未声明
    pub source: String,
}

/// 受理回执：Queued 时 run_id 尚未分配
pub struct RunAgentReceipt {
    pub submission_id: SubmissionId,
    pub instance_id: AgentInstanceId,
    pub disposition: RunDisposition,        // Started { run_id } | Queued { position }
}

/// 等待终态
pub struct SubmissionReport {
    pub submission_id: SubmissionId,
    pub run_id: Option<RunId>,
    pub outcome: SubmissionOutcome,
    pub abort_requested: bool,
    pub errors: Vec<AgentError>,
}
pub enum SubmissionOutcome {
    Executed(RunReport),
    CancelledBeforeStart,
    NotProcessed(NotProcessedReason),       // Failed { run_id, errors } | StartFailed | Faulted | Closing
}
pub struct RunReport {
    pub run_id: RunId,
    pub outcome: LoopOutcome,               // Completed | Stopped | Interrupted | Failed
    pub reply: Option<String>,
    pub stop_reason: Option<StopReason>,
    pub turn_count: usize,
    pub usage: UsageSummary,
    pub safe_exit: bool,
    pub errors: Vec<LoopError>,
}

/// 取消与状态
pub struct AbortReceipt {
    pub instance_id: AgentInstanceId,
    pub run_id: Option<RunId>,
    pub disposition: AbortDisposition,      // Accepted | AlreadyInterrupting | NotRunning | StaleRun
}
pub struct AgentSnapshot {
    pub identity: AgentIdentity,            // { runtime_id, session_id, agent_instance_id }
    pub agent_state: AgentState,            // { status: Idle|Busy|RequiresAction, loop_status, agent_status }
    pub interactive: bool,                  // 实例冻结的交互式语义（§5.7）
}

/// 运行预算：`RunAgentRequest.loop_limits: Option<LoopLimits>` 按 Run 传入（None = 引擎默认）；
/// `LoopLimits{max_turns, max_tokens, max_tool_calls, max_continuations}`。
```

**要点**

1. 子代理调用 Runtime 只需两步：`run_agent(RunAgentRequest)` 受理 →（同步形态）`wait_submission(session_id, submission_id)` 取终态；后台形态不等待。
2. `run_id` 由 Runtime 在出队时分配，子代理只持有 `submission_id` 与（可选）回执里的 `run_id`。
3. 终止按会话粒度：`abort(session_id)` 只中断**活动 Run**，排队输入不受影响；要彻底停止必须 `dispose(session_id)`（把排队输入结算为 `NotProcessed(Closing)`）。
4. Runtime **不会自动回收实例**：子代理终态后由子代理插件显式 `dispose(subagent_session_id)`，并对 `NotFound/Disposed` 幂等处理。
5. 报告保留 `outcome_retention`（默认 3600s）与 `outcome_capacity`（默认 1024）之后报 `ReportExpired`；子代理应在保留期内完成通知与结果读取。

---

## 3.1.6.12 实现状态与 TODO

> 本表是文档与实现之间的"欠账清单"，按**实际交付**分三档：✅ 已落地 / 🟡 已降级（路径在、能力缺）/
> ⛔ 未落地。降级项只接端口、不做能力；替换 provider 或补映射即可启用，不改变上层业务代码。
> 门禁现状：catalog/SSOT/边界/测试布局/workspace 全绿，`coordination-smoke` 退出码 0（8 步）。

| 能力 | 当前状态 | 依赖/前置 | 接线点 | 验收 |
|---|---|---|---|---|
| 子代理定义目录 | ✅ 已落地 | `subagent-management`（`codeagent.subagent.catalog`） | `SubagentDefinition::resolve_definition`（§2.7） | 定义可查、`mode` 过滤、`Primary` 拒绝 |
| 同步子代理 | ✅ 已落地 | session / agent_runtime / tool_runtime | `Subagent::dispatch` → `SyncExecution::execute` | `create_session`→`run_agent`→`wait_submission` 返回 `SyncResult` |
| 终止 / 续命 / 结果查询 / 批量等待 / 列表 | ✅ 已落地 | 进程内派发台账（`DispatchGate`） | `terminate`/`resume_stopped`/`get_subagent_result`/`wait_subagents`/`list_subagents` | 终态、摘要、用量、输出位置可读；归属校验生效 |
| 恢复候选 + 批量恢复 | ✅ 已落地（进程内） | 派发台账 | `query_recovery_candidates`/`batch_recover` | 只列 `Failed` 且 `error_type` 已知的记录；推荐/手动分类；单个失败不影响其余 |
| 派发门控（深度 5 / 会话并发 10） | ✅ 已落地 | `GateSettings`（3 个兼容环境变量） | `DispatchGate::reserve`（`subagent/gating.rs`） | 超限返回 `NestedDepthExceeded`/`ConcurrencyExceeded`；先深度后并发 |
| 模型解析（inherit / provider-model / 裸名 + effort） | ✅ 已落地 | 模型服务允许空 provider | 派发层解析 → `AgentOptions.model`（§2.7） | 三类取值可解析；`effort` → `reasoning_effort` |
| 四个工具 + 有序清理 | ✅ 已落地 | tool_runtime | `tools/{agent_tool,team_tools,message_tool}.rs`；defer 内 `unregister` → `drain_registration` | 注册名恰为 `Agent/TeamCreate/TeamDelete/SendMessage`；清理不残留 |
| `interactive` 语义 | ✅ 契约已落地，Runtime 已接入 | agent-runtime | `status(session).interactive`（§5.7） | 默认 `true`；fork 判定可用 |
| 后台子代理（异步执行 + 通知） | 🟡 已降级：路径在、Task 缺 | 任务运行时 | `TaskRuntimePort`（当前 `DisabledTaskRuntime`） | 端口不可用时 `actual_form = Sync`、不登记任务、不发 `task.*`；可用时 `register` + 立即返回 |
| 继承型 fork | 🟡 已降级：在 `fork_session` **之前**拒绝 | 任务运行时 + `fork_session` 真实实现（当前桩） | `InheritedExecution::execute` | 缺能力返回 `BackgroundUnavailable`；不产生孤儿会话；`workspace_*` 恒 `None`（隔离未落地） |
| 2 个恢复 REST 路由 | ⛔ 未落地（N1） | http-server / SDK 交付单元 | §3.1.6.6 §2 | 路由可调用、错误信封按 `plugin-http` |
| `task.*` 事件 + SSE | ⛔ 未落地（N2） | Task 插件发射 + bootstrap `EventMapping` | `TaskRuntimePort` + §3.1.6.6 §3 | 4 类事件按 core-wire、SSE 可见 |
| 真实 `TaskService` 集成 | ⛔ 未落地（N3） | Task 插件（`reserved`） | `TaskRuntimePort` provider | 登记/推进/结算/终止走真实任务台账 |
| 隔离工作副本（临时 worktree） | ⛔ 未落地（N6） | `session-worktree` / `WorkspaceProvider` | `InheritedExecution`（当前不建） | 继承型可建可收尾；有变更保留 |
| 附件瀑布 Mapper | ⛔ 未落地（N5） | context/attachments 序列化注册 | 团队名册静态段之外 | 邮箱排空、心跳状态注入 |
| 模型角色别名 `smallModel/mainModel/deepModel` | ⛔ 未落地（N9，**显式失败**） | `ModelSelector.resolve_role` + `SessionModelChoice → ModelRef` | 定义解析 | 返回 `UnsupportedModelAlias`，不静默丢配置 |
| 跨重启续命/恢复 | ⛔ 未落地（N10） | 持久化派发台账 | `resume_stopped`/`batch_recover` | 重启后按 `SessionRecordMissing` 拒绝（当前行为即契约） |
| per-run 预算 `loop_limits` | ⛔ 未落地（N8） | agent-runtime-contracts + Runtime worker | `RunAgentRequest.loop_limits` | 定义 `max_turns` 可强制 |
| 通知去重/预算 | ⛔ 未落地 | 任务运行时（`finish` 防重 + `EventMarkers`） | 结果层 | 单终态单通知、每轮预算 |
| 上下文插件消费 `AgentOptions.system_prompt` | 上游接入项 | context-prompt | 派发层写入 `AgentOptions.system_prompt`（§2.7） | 定义提示在上下文中生效 |
| 子会话清理（父会话删除/关闭） | 待定 | 会话删除能力 | 子代理清理流程 | 删除子会话与通知记录；**展示/导出/列表归 TUI/SDK，不在本方案** |
