# Agent协同 · 子代理设计：数据模型

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.5 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.5 数据模型设计

### 1. 存储模型说明

本子模块**不涉及数据库表**：持久化资产是**子会话转录**（每个子代理一个会话，由会话管理维护）与
**子代理元数据**（`{session_data_dir}/subagents/agent-<id>.meta.json`，见 §4.1，只读旁路副本）。
不单独建任务输出文件（输出=子会话转录）；代理定义由 `SubagentCatalogService` 提供（§2.7，已实现）。
**恢复候选读盘**：来自持久化派发台账（`_ledger/agent-<id>@<parent>.ledger.json`），内存未命中时回读；每个父会话最多保留 20 条终态记录。元数据文件不参与候选判定。上一进程遗留的 `Pending`/`Running` 投影为 `Terminated` + `process_crashed`，属于候选。

> **主键与最后更新时间适用性说明**：会话转录以消息序列号为主键（文件 mtime 即最后更新时间）；
> 代理定义文件以路径为主键、frontmatter `name` 为逻辑主键；并发计数与深度台账纯进程内，派发记录
> 则“活跃在内存、终态落盘”，重启后按需回读。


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

**磁盘布局**（沿用既有会话转录；除转录之外只新增一份元数据，见 §4.1）：

```text
{config_home}/projects/{净化后的cwd}/{父会话ID}.jsonl                     # 父会话转录
{config_home}/projects/{净化后的cwd}/{子代理ID}.jsonl                     # 普通子代理 = 子会话转录
{config_home}/projects/{净化后的cwd}/{fork返回的会话ID}.jsonl             # 继承型 fork 子会话转录（含 forkedFrom）
{config_home}/projects/{净化后的cwd}/{父会话ID}/subagents/agent-{子代理ID}.meta.json   # 子代理元数据（§4.1）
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

#### 4.1 子代理元数据文件（`agent-<id>.meta.json`）

除子会话转录之外，每次派发还落一份**元数据**：子会话建好之后、`run_agent` 受理之前写入
（`SubagentMetadataStore::write_metadata`，三种执行形态各一次）。

```text
{config_home}/projects/{净化后的cwd}/{父会话ID}/subagents/agent-{子代理ID}.meta.json
```

- 目录 `subagents/` 挂在**父会话**的会话目录下（与子代理转录同一套布局）；不存在时由存储层
  `create_dir_all` 建出，读取路径不建目录。
- 文件名由子代理标识决定（等于子会话标识），一份元数据对应一个子代理；重复写入是**整体替换**，
  不追加、不合并。
- 正文全部字段**可选**：没有事实的字段整个键都不出现（不是 `null`），读方据此区分"未知"与
  "已知为空"。字段名是 `camelCase`（父会话字段特意用 `parentID`），属于文件格式契约。
- 生命周期内写两次：派发时写身份字段与 `startTime`；子代理收场时由结果层在首次写入台账终态时
  读回文件，补 `status`（`completed`/`failed`/`terminated`）与 `endTime`。重复的终态通知不改台账，
  也不改写文件。续命（同一身份的新一次运行）在运行期间保留上一次终态，等这次收场再覆盖——
  文件表达的是"最后一次收场"，不是实时运行状态。

```json
{
  "agentType": "code-reviewer",
  "worktreePath": "/tmp/worktrees/agent_aaaa",
  "nestedAgentDepth": 1,
  "description": "审查 src/agent.rs 的变更",
  "parentID": "8f14e45f-4a7b-4c3d-9e2f-1a2b3c4d5e6f",
  "startTime": "2026-12-10T12:00:00Z",
  "status": "completed",
  "endTime": "2026-12-10T12:05:00Z"
}
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `agentType` | `string?` | 派发请求里的代理类型；未声明（走通用代理）时不出现 |
| `worktreePath` | `string?` | 隔离工作区路径；默认不隔离时**不出现**（`session-worktree` 未落地，见 §3.1.6.12） |
| `nestedAgentDepth` | `number?` | 嵌套深度：主会话直接派发为 1，每嵌套一层加一 |
| `description` | `string?` | 派发时的任务描述；空描述按"没有"处理 |
| `parentID` | `string?` | 派发所属的父会话标识；让文件脱离目录也能自描述归属 |
| `status` | `string?` | 最后收场的终态；运行中**不写**，旧文件没有该字段 |
| `startTime` | `string?` | 本次派发开始时间（RFC 3339） |
| `endTime` | `string?` | 进入终态的时间（RFC 3339）；尚未收场时不出现 |

**与派发台账的关系**：元数据是**落盘副本**，台账（`DispatchRecord`）是运行期事实源；台账另有一份跨重启
落盘副本（`_ledger/agent-<id>@<parent>.ledger.json`），终态写盘后从内存删除。两者不一致时以台账/落盘副本为准；
元数据文件不参与恢复候选（见下方 §6）。
**写入失败不改写派发结果**：元数据是诊断、恢复定位与下级会话查询用的旁路事实，写不进去只记一条 WARN。

**只读消费方**：`session.children`（`session-controller` 插件）按 `list_children` 得到的子会话标识
逐个 `read_metadata`，用元数据判定这个下级会话是不是子代理并取 `parentID`，再补会话元数据快照里的
`first_prompt` 与会话详情的消息条数/时间；没有元数据、元数据损坏或 `parentID` 不一致的下级会话被跳过。
响应保持契约的 `SessionArray`（`core-wire` 的 `Session`），只填 `Session` 已声明的字段；元数据里的
`agentType`/`description`/终态/起止时间**不进入**这个响应。元数据存储由独立服务槽
`SubagentMetadataService`（`codeagent.agent.subagent-metadata`）发布，消费方不需要依赖整个协同服务。

**会话目录来源**：契约侧已提供 `SessionApi::get_session_data_dir`（`CodeAgentContracts` ≥ `f49163b1`），
但本仓 `Cargo.lock` 仍钉在 `4a5c9a5c`（没有该方法），且 Core 的 `session-management` 尚未实现它。
在此之前由 mock 端口（`SessionDataDirectory` + `MockSessionDataDirectory`）按 `{session_data_root}/{session_id}`
拼出目录；升级依赖的前置条件与替换点见 §3.1.6.6 §1.7（`TODO(session-data-dir)`）。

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
- **恢复候选来源**：持久化派发台账（`_ledger/agent-<id>@<parent>.ledger.json`），不是父会话转录、也不是任务运行归档；
  内存未命中时回读；每个父会话最多保留 20 条终态记录，被淘汰的标识按“从未登记”处理；
- 上一进程遗留的 `Pending`/`Running` 投影为 `Terminated` + `process_crashed`，属于候选并可续命；
- 本模块**不维护五态投影、不写 sidecar 状态**；台账只用于运行期门控、结果查询与恢复候选。

**恢复候选**：由台账算出——`Failed` 且 `error_type ∈ {rate_limit, api_error, no_response_requested}`，
或 `Terminated` 且 `error_type == process_crashed`。`error_type` 来自失败分类；恢复永远由调用方通过
`batch_recover` 选择，推荐等级统一 `recommended_retry`（不再比较后续成功终态）。其余 `Terminated`
记录可续命但不是候选。上游失败分类（C8）尚未落地，见 `14-status-and-todo.md`。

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

fork（继承型）只在**交互式**运行中可用。交互式语义是**进程级**事实：宿主在装配开始时按启动方式发布
`LaunchContextService`（一次性的 CLI 运行 `codeagent -p`/`--print` 是非交互式，TUI、SDK、`serve`、托管服务等
其余启动都是交互式），Agent Runtime 在创建实例时读取并冻结到实例快照，可按会话/agent 查询。
`run_agent` 的请求不携带该语义，单次输入不能改写它。

**契约（已落地）**：

- `LaunchContextService`（`core-runtime-services`，Service 名 `codeagent.launch-context`）：`mode()` 返回
  `LaunchMode::Interactive` 或 `LaunchMode::NonInteractiveCli`。插件把它声明为可选依赖；宿主没有发布时按交互式。
- `AgentContext.interactive: bool`：实例创建时从启动上下文取得的值；旧快照缺失时按 `true` 解析。
- `AgentSnapshot.interactive: bool`：`status/list` 暴露，同一进程内的实例取值一致。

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

