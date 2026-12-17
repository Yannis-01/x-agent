# 子代理与 Agent Team 解耦设计方案（Phase 2 目标）

> **收编说明（2026-12-16）**：本文原为外部提案（`decoupled-design.md`），按用户决策收编为 agent_coordination 拆分的 **Phase 2 目标文档**：未实施、不阻塞 Phase 1（[拆分实现设计](2026-12-16-agent-coordination-split-design.md)，以下称「Phase 1 设计」）。收编裁决：
>
> 1. **与 Phase 1 冲突处以 Phase 1 已定决策为准**：工具面为六工具（`Agent`/`SendMessage`/`TeamCreate`/`Teammate`/`TeamMessage`/`TeamDelete`，本文 §8 的五工具、`Agent` 参数简化与「无子代理消息工具」不采纳）；`agent_team` 默认挂载 + `team.enabled` 开关（本文 §3 的可选装配与砍开关不采纳）；契约、事件与错误码在 Phase 1 原样迁移。本文的 `subagent`/`subagent-contracts`/`SubagentService`/`SubagentError` 与 Phase 1 定名**一致**（2026-12-16 用户定名插件为 `subagent`）。
> 2. **本文的深水项即 Phase 2 范围**：成员改为经 `SubagentService` 的 `persistent` 派发（agent_team 不再直连运行时与会话服务）、`list_sessions_by_meta` 基础层扩展、`subagent.*` 事件族与完成通知推入父会话、`SubagentService`/`DispatchRecord` 契约重设计、唤醒改经 `send`（根治冻结选项问题）。
> 3. **事实核查备注**（2026-12-16 实测）：§13「基础层无业务词汇」当前不成立——session-management 源码有 115 处 subagent/team 词汇（`subagents/` 转录目录布局是既定存储契约、`teammate_mailbox`/`team_context` 附件名、`teamName` 编码位等），task-jobs 干净，agent-runtime 6 处；列为长期方向。§2 问题 2 把「重冻内核目录」归因于团队工具不完全准确——重冻由**全部协同工具晚注册**驱动（Phase 1 设计 §4.7），可选装配省不掉该机制。
> 4. 原文「取代 `subagent.md`、`team.md`」的取代关系在 Phase 2 落地时生效，收编时未生效。
>
> 以下为原文，未改动。

---

> 状态：提案，未实施
> 日期：2026-12-16
> 范围：`subagent` 派发与 `agent_team` 的职责边界、工作流、生命周期、状态与通知，以及它们对基础插件的要求
> 基线：Core `4f7238716`
> 取代关系：本文替代 `subagent.md`、`team.md` 及其子目录中的拆分前设计中与本文冲突的部分；与本文不冲突的流程细节继续有效

## 1. 设计原则

**业务管理动作和流程控制全部留在业务插件内部。** 派发门控、状态机、任务登记、结果回报、成员唤醒、协商关闭、孤儿回收，都由 `subagent` 和 `agent_team` 自己完成。

**基础插件只提供机制，不感知业务。** 会话、运行时、任务登记簿、上下文附件服务不知道什么是子代理、团队成员、leader。它们提供的是创建会话、提交输入、等待终态、登记任务、注入上下文这些对任何调用方都成立的能力。

**基础层允许承载不透明元数据。** 业务插件可以在会话元数据里写入自己的归属与标签，键值内容由写入方解释，基础层只负责存取、隔离和按写入方清理。

**关系是一方声明，不是双方契约。** 一个会话归属于谁，只有声明它的插件知道。其他插件通过该插件发布的服务查询，不直接读取它的私有文件。

**依赖方向单一。** 业务插件依赖契约，不依赖彼此的实现 crate。`agent_team` 消费 `subagent` 发布的服务槽，反向不成立。

## 2. 现状问题

| 问题 | 位置 | 后果 |
|---|---|---|
| 子代理派发与团队编排同处一个插件 | `agent-coordination` 的 `subagent` 与 `team` 模块 | 9 个必需服务缺任何一个，普通派发也不可用 |
| 团队工具进入默认装配 | `bootstrap` 的 `mount_agent_coordination` | 团队靠特性开关关闭，不能靠不挂载关闭；装配层要为它重冻内核工具目录 |
| `Agent` 工具承担两种职责 | 工具按 `team_name`/`member_name` 分流 | 团队分支静默忽略 `subagent_type` 等参数 |
| 服务槽聚合两个端口 | `AgentCoordinationService { subagent, team }` | 只要团队的消费者也要依赖整个服务 |
| 唤醒依赖冻结选项 | leader 的 `AgentOptions` 逐字段一致才唤醒 | 不一致时静默跳过，汇报滞留到用户下次驱动 |

## 3. 目标结构

| 插件 | 装配 | 发布的服务 | 注册的工具 |
|---|---|---|---|
| `subagent_management` | 默认 | `SubagentCatalogService` | 无 |
| `subagent` | 默认 | `SubagentService`、`SubagentMetadataService` | `Agent` |
| `agent_team` | 可选 | `AgentTeamService` | `TeamCreate`、`TeamDelegate`、`TeamMessage`、`TeamClose` |
| `task_jobs` | 默认 | `TaskJobsService` | 无 |

契约按归属拆成 `subagent-contracts`、`agent-team-contracts` 两个 crate，`agent-coordination-contracts` 在迁移完成后删除。`subagent-management-contracts`、`task-jobs-contracts` 保持不变。

`agent_team` 不在默认装配计划内，由产品在 `HostAssembly` 中按需追加。装配顺序由提供方先于消费方自动推导，组合根不再为团队重冻工具目录。

## 4. 领域模型

### 4.1 三类对象

| 对象 | 归属插件 | 说明 |
|---|---|---|
| 派发记录 | `subagent` | 一次委托：父会话、子会话、定义、形态、状态、任务编号 |
| 团队档案 | `agent_team` | 一个团队：名册、leader 会话、模式、修订号 |
| 成员 | `agent_team` | 名册中的一行：成员名、颜色、成员会话、状态、当前任务编号 |

子会话和成员会话都是普通会话。子会话由 `subagent` 创建，成员会话由 `agent_team` 经 `SubagentService` 创建。

### 4.2 身份标注

创建子会话时，`subagent` 写入以下会话元数据，`plugin_name` 固定为自己的插件名：

| 键 | 值 | 用途 |
|---|---|---|
| `parent` | 父会话标识 | 归属查询、级联清理 |
| `dispatch_id` | 派发记录标识 | 从会话反查派发记录 |
| `form` | 执行形态 | 展示与诊断 |

成员会话在此基础上由 `agent_team` 追加自己的元数据：

| 键 | 值 |
|---|---|
| `team` | 团队名 |
| `member_name` | 成员名 |

两套元数据的 `plugin_name` 不同，互不覆盖。会话服务只按写入方存取，不解释键值。

### 4.3 派发记录

```rust
pub struct DispatchRecord {
    pub dispatch_id: DispatchId,
    pub parent_session: SessionId,
    pub child_session: SessionId,
    pub definition: AgentTypeName,
    pub form: ExecutionForm,
    pub state: DispatchState,
    pub task_id: Option<TaskId>,
    pub created_at: DateTime<Utc>,
    pub settled_at: Option<DateTime<Utc>>,
}

pub enum ExecutionForm { Sync, Background, InheritedFork }

pub enum DispatchState { Dispatched, Pending, Running, Completed, Failed, Terminated, Rejected }
```

派发记录由 `subagent` 持有，落在父会话数据目录的 `subagents/agent-<id>.ledger.json`。这是派发关系的唯一事实源。

### 4.4 团队档案

```rust
pub struct TeamManifest {
    pub team_id: TeamId,
    pub team_name: String,
    pub leader_session: SessionId,
    pub mode: TeammateMode,
    pub members: Vec<MemberRow>,
    pub revision: u64,
    pub updated_at: DateTime<Utc>,
}

pub struct MemberRow {
    pub member_name: String,
    pub color: Color,
    pub member_session: SessionId,
    pub dispatch_id: DispatchId,
    pub state: MemberState,
    pub task_id: Option<TaskId>,
}

pub enum TeamState { Forming, Active, Disbanding, Disbanded }
pub enum MemberState { Spawned, Idle, Running, ShutdownRequested, Exited }
```

档案由 `agent_team` 持有，原子写并带修订号比较。成员的运行状态从 `SubagentService` 查询后投影到名册，不另存一份运行时状态。

## 5. 基础插件的扩展点

以下扩展点都不含业务词汇。

### 5.1 会话元数据（已有，无需改动）

`SessionMetaApi` 按 `(plugin_name, name)` 隔离，支持 `set_session_meta`、`get_session_meta`、`get_session_metas`、`delete_session_meta`。本方案直接使用，不新增字段。

### 5.2 会话生命周期事件（已有，无需改动）

`session.created`、`session.closed`、`sse.session.deleted` 已存在。业务插件订阅它们做级联清理。`session.closed` 的载荷需要包含会话标识，当前已满足。

### 5.3 提交终态等待（已有，无需改动）

`AgentRuntimeApi::wait_submission` 返回 `SubmissionReport`，其中 `SubmissionOutcome` 区分 `Executed`、`CancelledBeforeStart`、`NotProcessed`。业务插件为每次派发挂一个等待任务。

### 5.4 运行状态查询（已有，无需改动）

`AgentRuntimeApi::status` 返回 `AgentSnapshot`，其中 `AgentStatus` 有 `Idle`、`Running`、`Interrupting`、`Faulted`、`Disposing`、`Disposed`。

### 5.5 上下文附件（已有，无需改动）

`ContextAttachmentsApi::register_static_section` 按会话产出请求级附件；`register_attachment_serialize_service` 把附件转成会话消息。团队名册和邮箱未读通过这两处注入。

### 5.6 按写入方枚举会话（新增）

当前 `SessionMetaApi` 只能按会话读元数据，不能按 `plugin_name` 和键值反查会话。级联清理和重启恢复需要这个方向。

```rust
pub struct MetaQuery {
    pub plugin_name: String,
    pub name: String,
    pub value: MetaValue,
}

fn list_sessions_by_meta(&self, query: &MetaQuery) -> BoxFuture<Result<Vec<SessionId>, MetaError>>;
```

实现只做等值匹配，遍历元数据投影。会话数量在万级以内时可接受；超过后由会话服务加索引，接口不变。

### 5.7 准入身份守护（已有，无需改动）

`agent-runtime/input.admission` 瀑布允许监听方拒绝改写实例身份的输入。`subagent` 和 `agent_team` 各自只守护自己标注过的实例，判断依据是元数据，不是运行时的字段。

## 6. 子代理插件

### 6.1 职责

解析定义、门控、创建会话、提交运行、登记任务、结算结果、回报父级、续命与恢复。

### 6.2 状态机

```
Dispatched → Pending → Running ─┬→ Completed
   │                             ├→ Failed
   │                             └→ Terminated
   └→ Rejected
```

| 状态 | 进入条件 | 退出条件 |
|---|---|---|
| Dispatched | 门控通过 | 会话创建成功转 Pending，失败转 Rejected |
| Pending | 提交已受理 | 开始执行转 Running |
| Running | 首个进度回报 | 提交终态到达 |
| Completed | `Executed` 且结果正常 | 终态 |
| Failed | `Executed` 失败或 `NotProcessed` | 可经续命回到 Pending |
| Terminated | 终止操作或父会话级联 | 终态 |
| Rejected | 门控或受理失败 | 终态 |

状态迁移全部由 `subagent` 内部的派发协调器执行，每次迁移写台账并发射事件。

### 6.3 派发流程

```
模型调用 Agent(prompt, type, background?)
→ 校验入参与调用方身份
→ 解析定义（SubagentCatalogService）
→ 门控：嵌套深度、单会话并发、嵌套层禁止后台
→ 创建子会话（SessionService，写入 4.2 的元数据）
→ 组装 AgentOptions，提交 RunAgentRequest
→ 受理成功：登记 Task（后台形态），返回 agent_id
→ 受理失败：删除子会话，释放门控额度，返回结构化拒绝
```

同步形态在同一调用内等待 `wait_submission`，返回结果摘要。后台形态立即返回，等待任务在后台执行。

### 6.4 结果回报

后台形态的提交终态到达后，`subagent` 执行以下顺序：

1. 更新派发记录状态，写台账。
2. 结算任务（`finish` 或 `stop`）。
3. 向父会话提交一条结构化输入，内容是完成通知。这条输入带 `SubagentCompletion` 附件，经附件服务序列化成用户侧消息。
4. 发射 `subagent.settled` 事件。

父会话的下一轮会读到这条通知。通知只包含派发标识、状态、摘要和输出位置，不含子会话转录。

### 6.5 终止与级联

| 触发 | 处理 |
|---|---|
| 父级调用终止 | 中断子会话当前运行，结算任务，记录置 Terminated |
| 父会话关闭 | 订阅 `session.closed`，按元数据反查归属会话，逐个终止 |
| 父回合中止 | 同父会话关闭 |
| 进程重启 | 启动时扫描台账，未终态记录按 `process_crashed` 投影为 Terminated，纳入恢复候选 |

### 6.6 续命与恢复

续命是给已结束的派发追加一轮输入：复用原子会话，重新提交，重新登记任务。派发记录回到 Pending。恢复候选来自台账中 `Failed` 且失败分类可恢复的记录。

### 6.7 对外接口

```rust
pub trait SubagentService: Send + Sync {
    fn dispatch(&self, request: DispatchRequest, caller: CallerContext) -> BoxFuture<Result<DispatchHandle, SubagentError>>;
    fn send(&self, handle: &DispatchHandle, text: &str) -> BoxFuture<Result<(), SubagentError>>;
    fn terminate(&self, handle: &DispatchHandle, origin: CancelOrigin) -> BoxFuture<Result<(), SubagentError>>;
    fn wait(&self, handle: &DispatchHandle) -> BoxFuture<Result<DispatchOutcome, SubagentError>>;
    fn query(&self, parent: &SessionId) -> BoxFuture<Result<Vec<DispatchSummary>, SubagentError>>;
    fn recover(&self, parent: &SessionId, ids: &[DispatchId]) -> BoxFuture<Result<RecoveryReport, SubagentError>>;
}

pub struct DispatchRequest {
    pub parent_session: SessionId,
    pub definition: AgentTypeName,
    pub prompt: String,
    pub form: ExecutionForm,
    pub persistent: bool,        // 成员派生时为 true
    pub task_label: String,
}

pub struct DispatchHandle {
    pub dispatch_id: DispatchId,
    pub child_session: SessionId,
    pub task_id: Option<TaskId>,
}
```

`persistent = true` 时，派发记录不随单轮结束而关闭，供团队复用。

## 7. Agent Team 插件

### 7.1 职责

团队档案、成员名册、成员间消息、成员唤醒、协商关闭、强杀、孤儿回收、leader 上下文注入。

### 7.2 与子代理的关系

成员是 `persistent = true` 的派发。`agent_team` 不创建会话、不提交运行、不接触运行时和会话服务，全部经 `SubagentService` 完成。成员会话的 `parent` 是 leader 会话。

### 7.3 团队生命周期

```
Forming → Active → Disbanding → Disbanded
```

| 阶段 | 触发 | 处理 |
|---|---|---|
| Forming | leader 调用 `TeamCreate` | 写档案，绑定 leader 会话 |
| Active | 首个成员加入 | 名册可查询 |
| Disbanding | leader 调用 `TeamClose` 或 leader 会话关闭 | 向全部成员发关闭请求，等待收场 |
| Disbanded | 全部成员退出 | 删除档案 |

### 7.4 成员生命周期

```
Spawned → Idle ⇄ Running → ShutdownRequested → Exited
```

| 状态 | 含义 |
|---|---|
| Spawned | 派发已受理，首轮尚未开始 |
| Idle | 上一轮已结束，等待新输入 |
| Running | 正在执行一轮 |
| ShutdownRequested | 已收到关闭请求，当前轮结束后退出 |
| Exited | 已终止，从名册移除 |

成员的 Idle 与 Running 由 `subagent.settled` 事件和 `SubagentService::wait` 驱动，`agent_team` 只维护名册投影。

### 7.5 成员间消息

成员之间不直接对话，消息全部经团队邮箱中转：

```
成员 M1 调用 TeamMessage(to=M2, text)
→ agent_team 校验 M1、M2 在册
→ 写入 M2 的邮箱分片
→ 若 M2 空闲，经 SubagentService::send 向 M2 的会话提交输入（唤醒）
→ M2 下一轮读到消息
```

邮箱是每收件人一个追加文件，带读取游标。注入成员上下文时按游标读未读，注入后推进游标。

### 7.6 leader 上下文

leader 每轮请求前，`agent_team` 通过静态附件段注入名册快照；邮箱有未读时通过动态附件注入。leader 因此不需要主动查询团队状态。

### 7.7 关闭与回收

| 操作 | 处理 |
|---|---|
| 协商关闭 | 向成员提交关闭请求，等待当前轮结束；成员可拒绝并给出原因 |
| 强制终止 | 经 `SubagentService::terminate` 中断 |
| 解散 | 先协商，超时后强杀，删除档案 |
| 孤儿回收 | 插件启动时扫描档案，leader 会话不存在的团队直接回收 |

### 7.8 对外接口

```rust
pub trait AgentTeamService: Send + Sync {
    fn create_team(&self, request: CreateTeamRequest) -> BoxFuture<Result<TeamInfo, TeamError>>;
    fn add_member(&self, request: AddMemberRequest) -> BoxFuture<Result<MemberInfo, TeamError>>;
    fn delegate(&self, request: DelegateRequest) -> BoxFuture<Result<(), TeamError>>;
    fn send_message(&self, request: MemberMessageRequest) -> BoxFuture<Result<(), TeamError>>;
    fn request_close(&self, team: &TeamName, member: &MemberName, caller: &CallerContext) -> BoxFuture<Result<(), TeamError>>;
    fn disband(&self, team: &TeamName, caller: &CallerContext) -> BoxFuture<Result<(), TeamError>>;
    fn query(&self, team: &TeamName) -> BoxFuture<Result<TeamDetail, TeamError>>;
}
```

## 8. 工具面

| 工具 | 插件 | 入参 | 说明 |
|---|---|---|---|
| `Agent` | `subagent` | `prompt`、`type`、`background?` | 普通派发，不再接受团队参数 |
| `TeamCreate` | `agent_team` | `name`、`description?`、`mode?` | 建队 |
| `TeamDelegate` | `agent_team` | `team`、`member?`、`prompt`、`name?` | 给成员派任务，成员不存在时创建 |
| `TeamMessage` | `agent_team` | `team`、`to`、`text` | 成员间消息 |
| `TeamClose` | `agent_team` | `team`、`member?` | 关闭成员或解散团队 |

团队工具只在 `agent_team` 被挂载时注册，不依赖特性开关。

## 9. 事件

| 事件 | 发布方 | 时机 | 公开 |
|---|---|---|---|
| `subagent.dispatched` | `subagent` | 受理成功 | 是 |
| `subagent.settled` | `subagent` | 提交终态 | 是 |
| `subagent.terminated` | `subagent` | 终止完成 | 是 |
| `team.created` | `agent_team` | 建队 | 是 |
| `team.member.joined` | `agent_team` | 成员加入 | 是 |
| `team.member.state` | `agent_team` | 成员状态迁移 | 是 |
| `team.inbox.message` | `agent_team` | 消息落盘 | 是 |
| `team.disbanded` | `agent_team` | 解散完成 | 是 |

公开投影由组合根登记。内部事件与公开事件是同一事实的两个视图，载荷只含业务标识和状态，不含提示词、转录和本机路径。

## 10. 持久化

| 数据 | 位置 | 写入方 |
|---|---|---|
| 派发台账 | `{session_data_dir(parent)}/subagents/agent-<id>.ledger.json` | `subagent` |
| 派发元数据 | `{session_data_dir(parent)}/subagents/agent-<id>.meta.json` | `subagent` |
| 会话归属元数据 | 会话元数据，`plugin_name = subagent` | `subagent` |
| 团队档案 | `{config_home}/teams/<team>/manifest.json` | `agent_team` |
| 成员邮箱 | `{config_home}/teams/<team>/mailboxes/<member>.jsonl` | `agent_team` |
| 成员身份元数据 | 会话元数据，`plugin_name = agent_team` | `agent_team` |

台账与档案都是原子写，修订号做比较。会话元数据与会话转录一同持久化，重启后可读。

## 11. 异常处理

| 场景 | 处理 |
|---|---|
| 定义不存在 | 派发前拒绝，不创建会话 |
| 并发或深度超限 | 派发前拒绝，释放额度 |
| 会话创建成功但提交失败 | 删除会话，记录置 Rejected |
| 提交终态为 `NotProcessed` | 记录置 Failed，纳入恢复候选 |
| 父会话关闭时终止失败 | 记录保持原状态，启动期扫描再次处理 |
| 团队档案损坏 | 保留原件，团队不可用，记日志 |
| leader 会话不存在 | 启动期回收团队 |
| 唤醒输入提交被拒 | 消息留在邮箱，下一轮重试 |
| 任务结算失败 | 派发状态照常迁移，任务状态由登记簿自查 |

## 12. 迁移步骤

1. 新建 `subagent-contracts` 和 `agent-team-contracts`，从 `agent-coordination-contracts` 搬运类型，原 crate 保留重导出。
2. 新建 `subagent` 插件，迁移派发模块，`Agent` 工具去掉团队参数。
3. 新建 `agent_team` 插件，迁移团队模块，成员派生改经 `SubagentService`。
4. 会话服务实现 `list_sessions_by_meta`。
5. 从默认装配计划移除团队挂载，删除 `refreeze_kernel_catalog` 的团队分支。
6. 更新插件清单与设计文档，删除 `agent-coordination-contracts`。

每一步可独立编译和验证。第 2 步完成后，普通派发不再受团队依赖影响。

## 13. 验收标准

| 项 | 标准 |
|---|---|
| 装配隔离 | 不挂载 `agent_team` 时，`Agent` 工具可用，团队工具不存在，内核目录不需要重冻 |
| 基础层无业务词汇 | `session-management`、`agent-runtime`、`task-jobs` 的源码中不出现 subagent、team、teammate、leader |
| 级联 | 父会话关闭后，归属它的子会话全部终止；重启后未终态记录被识别 |
| 成员消息 | 成员之间经邮箱中转，空闲成员被唤醒并读到消息 |
| 关闭 | 协商关闭可被拒绝并回传原因；强杀后名册、任务、会话三处一致 |
| 恢复 | 进程重启后团队能按档案恢复，孤儿团队被回收 |
| 门禁 | `check_plugin_boundaries.py`、`check_test_layout.py`、`cargo check --workspace --all-targets --locked` 通过 |
