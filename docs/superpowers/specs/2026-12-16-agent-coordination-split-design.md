# agent_coordination 拆分设计（subagent + agent_team）

> **定位**：把已交付的单 crate 插件 `agent_coordination`（`crates/core/plugins/execution-and-scheduling/agent-coordination`，131 个 `.rs`）拆成两个独立装配、**互不调用**的 L2 插件：`subagent`（子代理派发、门控、执行形态、结果与恢复）与 `agent_team`（团队档案、邮箱、身份、生命周期、关闭、审批、回收与事件）。
> **创建日期**：2026-12-16（v2，同日修订）
> **v2 修订（用户决策）**：工具面按「各自有工具」原则拆开——`SendMessage` 拆成 `SendMessage`（子代理）与 `TeamMessage`（团队）；`Agent` 只做子代理派发，团队分支提取为 `Teammate` 工具。v1 的跨插件懒租借（`lease_visible`）机制**整体取消**：两插件之间没有任何运行时调用。
> **关联**：[2026-12-07 agent-coordination 实现设计](2026-12-07-agent-coordination-plugin-design.md)（其「不拆成两个包」的裁决由本设计修订）、[Phase 2 目标](2026-12-16-agent-coordination-decoupled-phase2.md)（收编的外部提案，未实施）、[team/01-overview.md](../../execution-and-scheduling/agent_coordination/team/01-overview.md)、[subagent/01-overview.md](../../execution-and-scheduling/agent_coordination/subagent/01-overview.md)、[插件边界](../../plugin-boundaries.md)
> **不变的对外面**：7 条 REST 路径、传输 DTO、5 类 `team.*` 事件、三个兼容环境变量（`CODEAGENT_MAX_NESTED_AGENT_DEPTH`、`CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION`、`CODEAGENT3_DISABLE_BACKGROUND_TASKS`）、既有工具错误码集合。
> **有意变化的对外面（用户已批准）**：模型可见工具面——`Agent` 的 schema 去掉 `team_name`/`member_name`；`SendMessage` 变为子代理专用并恒注册；新增 `Teammate` 与 `TeamMessage` 两个团队工具。映射表见 §4.4。

## 1. 为什么拆（intent 与 why）

1. **装配级独立**：拆开后宿主可以只挂 `subagent`（子代理派发与消息完整可用），或按需不装 `agent_team`。现状的 `team.enabled` 特性开关只关行为，不关装配。
2. **体量**：现 crate 约 74 个源码文件 + 57 个测试文件；`src/subagent/`（约 30 文件）与 `src/team/`（约 28 文件）本就是两棵几乎不相连的模块树。
3. **消费面已经不对称**：仓内外部消费方（`skill-command-contracts`、`hook-management`、`session-controller`）**只用 subagent 侧**；team 侧只有模型工具与 5 条 REST。
4. **工具面按归属拆开（v2）**：用户 2026-12-16 决策接受模型可见面的变化，换取每个插件完整拥有自己的工具——两插件之间**零跨插件调用**，不存在懒租借、装配顺序约束与开关双快照问题。
5. **旧裁决的前提已消失**：2026-12-07 设计记录「不拆」的核心理由（`team/` 反向调用 `subagent/`、丢类型化 `DispatchInput`）在当前实现不成立：`TeamCoordinator` 派成员直接走 `AgentRuntimeService` + `SessionService`，两模块互相引用只剩 4 个纯函数工具（§4.5）。

## 2. 目标 / 非目标 / 反目标

**目标**

1. 两个 L2 插件（各一个 crate、各一个契约 crate）+ 一个公共适配器 crate（§4.5），catalog、SSOT、边界、测试布局、文档全部归位，**无残留引用**（旧 crate 与旧契约 crate 删除）。
2. 行为等价的范围：REST、事件、错误码、子代理派发与团队编排语义不变；工具面按 §4.4 的映射表**有意变化**（用户批准）。
3. 两插件之间没有生产依赖、没有运行时调用（`check_plugin_boundaries.py` 门禁天然满足）。

**非目标**

- 不做合并设计的目标态归位（Task / `agent-collaboration` 是另一条拆分轴，只在文档保留其表述）。
- 不改 REST 路径、DTO、`team.*` 事件与环境变量契约。
- 不改外仓：CodeAgentContracts（含 `agent-runtime-contracts`、`task-jobs-contracts`、`tool-execution-contracts`、`core-contracts`）与 CodeAgent-Cordis 一律不动。

**反目标（做了即失败）**

- 恢复任何跨插件运行时调用（懒租借、注入声明、回环服务槽）。
- 为共享 4 个纯函数或 `CallerView` 引入共享 crate（按 §4.5 复制）；**唯一例外**是 `TaskJobsRuntime` 适配器（约 372 行、两插件全量使用，提取到 `crates/common/`，先例 `agent-plugin-http`）。
- 修改 `task-jobs-contracts` / `agent-runtime-contracts` 等外仓契约。

## 3. 方案选型（Approaches）

| 方案 | 形态 | 取舍 | 结论 |
|---|---|---|---|
| A | 工具按「主身份」归属，跨插件分支经 `lease_visible` 按调用懒租借对方服务 | 模型可见面零变化；但保留一条跨插件运行时边、`team.enabled` 两插件分别快照、两插件互需对方契约 | ❌ 否决（v1 采用；v2 用户接受工具面变化后不再需要） |
| **B（v2 选定）** | 工具面完全按插件归属拆开：`Agent`/`SendMessage` 归 subagent；`Teammate`/`TeamMessage`/`TeamCreate`/`TeamDelete` 归 team | 两插件零跨插件调用、零装配顺序约束；`team.enabled` 只被 team 插件读取，双快照问题不存在；工具语义各自单一（无双分支 schema）。代价：模型可见面变化（§4.4 映射表） | ✅ 用户 2026-12-16 选定 |
| C | 根层「编排插件」持有合并工具面 | 仓库规则允许根层编排插件，但先例（`session_controller`、`task-jobs`）都是面向宿主的入口，不是工具外壳；为工具引入第三个插件成本大于收益 | ❌ 否决 |

选 B 后，v1 设计中的以下机制**全部取消**：工具执行体的 `lease_visible` 租借、`subagent_unavailable` 新拒绝码、`Agent` 工具的 `feature_disabled` 拒绝分支、subagent 插件对 `agent-team-contracts` 的依赖、subagent 插件对 `FeatureFlagSdk` 的读取、两插件装配顺序约束。

## 4. 目标形态

### 4.1 命名与目录

| 项 | subagent 侧 | team 侧 | 公共 |
|---|---|---|---|
| plugin_id | `subagent` | `agent_team` | —（非插件） |
| domain | `execution-and-scheduling` | `execution-and-scheduling` | — |
| 目录 | `crates/core/plugins/execution-and-scheduling/subagent/` | `crates/core/plugins/execution-and-scheduling/agent-team/` | `crates/common/task-jobs-adapter/` |
| 包名 | `codeagent-plugin-subagent` | `codeagent-plugin-agent-team` | `agent-task-jobs-adapter` |
| 契约 crate | `subagent-contracts`（`crates/core/contracts/subagent-contracts/`） | `agent-team-contracts`（`crates/core/contracts/agent-team-contracts/`，依赖 `subagent-contracts`） | — |
| Service 槽 | `SubagentService`（`codeagent.agent.subagent`） | `AgentTeamService`（`codeagent.agent.team`） | — |
| 日志 target | `codeagent_agent_subagent` | `codeagent_agent_team` | — |

旧 `codeagent.agent.coordination` 槽随拆分撤销。两个插件 crate 的 `package.metadata.codeagent` 各声明 `plugin_id` 与 `logical_plugins = [<自身>]`；SSOT 门禁要求的五个入口文件（`src/plugin.rs`、`src/plugin/factory.rs`、`src/descriptor.rs`、`tests/plugin.rs`、`tests/contract.rs`）两侧齐备。公共适配器 crate 走 `agent-plugin-http` 的既有形态：普通 path 依赖（不入 `workspace.dependencies` 表），不入插件目录，不受 SSOT 插件清单约束。

**命名（2026-12-16 用户定名）**：plugin_id 取 `subagent`（弃 v2 初稿的 `subagent_dispatch`）。它与 tools-and-extensions 域的 `subagent_management` 是**两个 L2、两个域**——后者只管定义目录与 `codeagent.subagent.catalog`，前者管派发与执行，插件边界文档对二者的分工表述本就如此，仓内无同名冲突（`subagent` / `subagent_management` 的 id、`codeagent-plugin-subagent` / `codeagent-plugin-subagent-management` 的包名、`subagent-contracts` / `subagent-management-contracts` 的契约名互不相同）。槽/错误/配置/挂载函数随插件名取 `SubagentService`、`SubagentError`、`SubagentConfig`、`mount_subagent`。

### 4.2 契约拆分

**`subagent-contracts`**（基础层，不依赖其它本仓业务契约）：

| 模块 | 内容 | 来处 |
|---|---|---|
| 根 | `CallerContext`、`BoxFuture`（从 `subagent` 模块提升到 crate 根，作为共享执行原语；team 侧经 `agent-team-contracts` 转引） | `subagent/{type,api}.rs` |
| `subagent/` | `Subagent` 端口、`SubagentMetadataStore`、`SubagentMetadata`、`DispatchInput`/`DispatchResult`/`RunMode`/`SubagentStatus`/`SubagentTask`/`SubagentMessageResult` 等类型 | 原样迁移 |
| `ports.rs` | `TaskRuntimePort`、`TaskRegistration`/`TaskHandle`/`TaskId`/`TaskKind`/`TaskProgress`/`TaskTerminalResult`/`TaskTerminalStatus`/`CancelOrigin`/`OutputRef`/`TaskError`/`TaskStatus`、`ToolCallRef` | 原样迁移（归属依据：两插件的类型都引用 `TaskId`——subagent 的 `SubagentTask` 与 team 的 `Member.task_id`；**不搬去 `task-jobs-contracts`——那是外仓**） |
| `workspace.rs` | `SubagentWorkspacePort`、`DisabledWorkspace`、`WorkspaceLease`、`WorkspaceRelease` | 原样迁移 |
| `error.rs` | `SubagentError` | 见下表 |
| `services.rs` | `SubagentService { pub subagent: Arc<dyn Subagent> }` + `SubagentMetadataService`（名与槽 `codeagent.agent.subagent-metadata` 不变） | 字段形态保持，消费方调用形状 `s.subagent.dispatch(..)` 不变 |

**`agent-team-contracts`**（依赖 `subagent-contracts`，取 `CallerContext`/`BoxFuture`/`TaskId` 等；契约间依赖有先例：`skill-command-contracts` 依赖过 `agent-coordination-contracts`）：

| 模块 | 内容 | 来处 |
|---|---|---|
| `team/` | `AgentTeam` 端口、team 类型（`TeamManifest`/`Member`/`TeamInfo`…）与 `events.rs`（13 类 `team.*` 声明，载荷仍复用 `core-wire::events::team`） | 原样迁移 |
| `approval.rs` | `ApprovalChoice`/`ApprovalReplyPort`/`UnavailableApprovalReply`/`ApprovalReplyError` | 原样迁移 |
| `error.rs` | `AgentTeamError` | 见下表 |
| `services.rs` | `AgentTeamService { pub team: Arc<dyn AgentTeam> }` | 新槽 |

**错误枚举拆分**（两枚举均 `#[non_exhaustive]` + `code()`；**全部既有 snake_case 稳定码原样保留**，`Display` 文案不变；`detail` 的进程内约束原文照搬）：

| 归属 | 变体 |
|---|---|
| 仅 `SubagentError` | `AgentTypeNotFound`、`AgentModeNotSubagent`、`CatalogueUnavailable`、`NestedDepthExceeded`、`ConcurrencyExceeded`、`NestedAsyncSubagentNotAllowed`、`BackgroundUnavailable`、`InheritForkNotInteractive`、`SessionNotFound`、`AgentNotFound`、`SessionRecordMissing`、`ModelAliasUnresolved` |
| 仅 `AgentTeamError` | `TeamNotFound`、`TeamExists`、`MembersStillActive`、`MemberNotFound`、`MemberExists`、`Archive`、`ArchiveCorrupt`、`MailboxWriteFailed`、`MailboxRead`、`InvalidMode`、`UnsupportedRuntime`（含 `hint`）、`ApprovalUnavailable` |
| 两侧各一份（同名同码同文案） | `MissingField`、`NotOwner`、`Meta`、`Runtime`、`Task`、`Cancelled`、`Internal` |
| `FeatureDisabled` | 保留在 `AgentTeamError`（`code = "feature_disabled"`），**但不再有任何工具发射它**：v2 里团队工具关闭时是「不注册」而不是「注册后拒绝」。REST 路径现状不受开关门控，变体留给未来门控扩展与兼容匹配 |

**不新增任何错误码**（v1 的 `subagent_unavailable` 随懒租借取消而撤销）。

### 4.3 服务槽与消费方

| 槽 | 发布者 | 消费方 |
|---|---|---|
| `SubagentService` | subagent | `hook-management`（只读代理执行器）、`skill-command-contracts::subtask`、`bootstrap`（default_plan / serving / runtime_plugins） |
| `SubagentMetadataService` | subagent（不变） | `session-controller`（children）、`bootstrap` |
| `AgentTeamService` | agent-team | `bootstrap`（host_activity 的团队摘要） |

**两插件互不消费对方的服务槽**；唯一的跨插件共享是类型层（`agent-team-contracts` → `subagent-contracts`）与公共适配器 crate（§4.5）。

### 4.4 工具面（v2 核心：按插件归属拆开）

| 工具 | 归属 | 注册门控 | 输入 | 行为 |
|---|---|---|---|---|
| `Agent` | subagent | 恒注册（现状同） | `description`、`prompt`（必填）；`subagent_type`、`run_in_background`、`inherit_context`、`name`（可选）——**去掉 `team_name`/`member_name`** | 只走 `Subagent::dispatch`；schema `deny_unknown_fields` 使旧式团队字段调用在 schema 校验即被拒 |
| `SendMessage` | subagent | **恒注册（有意变化）**——现状只有 `team.enabled` 打开才注册，是合并工具的产物；子代理消息是 subagent 自身能力 | `recipient`（子代理标识）、`message` | 走 `Subagent` 端口：运行中排队、已收场开新一轮（现状子代理分支原样）；执行模式保持 `Exclusive`（保守不变，后续放宽为 `Parallel` 是纯优化） |
| `TeamCreate` | team | `team.enabled` 打开才注册（现状同） | `name`、`description?`、`teammate_mode?` | 现状不变 |
| `Teammate`（新） | team | `team.enabled` 打开才注册 | `member_name`、`prompt`（必填）——即原 `Agent` 团队分支实际消费的字段（`CreateMemberRequest` 其余字段按现状传 `None`/`false`） | 走 `AgentTeam::create_member`；成功载荷与文案沿用原团队分支（`"the teammate joined the team and starts its first round"`）；执行模式 `Parallel`（沿用现 `Agent` 的两分支口径） |
| `TeamMessage`（新） | team | `team.enabled` 打开才注册 | `team_name`、`recipient`、`message`（必填）、`sender?` | 走 `AgentTeam::send_message`（邮箱路径原样）；执行模式保持 `Exclusive`（邮箱分片 `seq` 单写者不变量） |
| `TeamDelete` | team | `team.enabled` 打开才注册（现状同） | `team_name` | 现状不变 |

**工具面变化清单（用户已批准）**：flag 打开时 4 → 6 个工具；flag 关闭时 1 → 2 个（`Agent` + `SendMessage`）；`Agent` 与 `SendMessage` 的 schema 收窄；`Teammate`/`TeamMessage` 继承原双分支的团队路径语义（载荷、文案、错误码映射不变）。

**子代理定义的工具策略（C-3，`subagent/definition/tools.rs::tools_for`，v2 裁量）**：`tools_for` **保持 `Agent` 单名语义不变**——显式白名单仍只自动补 `Agent`，`deny` 含 `"Agent"` 挡的仍是派发本身，嵌套深度到达上限时仍不补。取向是**显式与归属一致**：subagent 插件不给其它插件的工具发默认许可，`Agent` 与 `Teammate` 是两个独立的策略旋钮。由此产生两个边界变化，随工具面拆分一并生效：①显式白名单的子代理定义不再顺带获得团队派生（需要时显式加 `Teammate`）；②`deny: ["Agent"]` 不再连带挡住 `Teammate`（要一并挡需同时 deny 两个名字——过去这是唯一的 worker 派生守卫，语义收窄必须写进修订横幅）。团队工具对子代理会话的可见性仍由定义自己的 allow/deny 与运行时默认工具集决定。仓内无任何自带定义引用这些工具名（已全量 grep），影响面只在用户自定义定义。

**工具描述文案（新/改，实施时以此为准，可微调措辞但不改语义）**：

- `Agent`：现文案去掉最后一句 "Give both team_name and member_name to spawn a teammate in your team instead."
- `SendMessage`：`"Send a plain-text message to a subagent you dispatched earlier, addressed by its id. A running subagent queues the message for its next round; a finished one is woken up with it."`
- `Teammate`：`"Spawn a teammate in your team to work on a task in its own session. The teammate joins the roster, reports back through the team mailbox, and stays available for further rounds."`
- `TeamMessage`：`"Send a plain-text message to a teammate's mailbox, addressed by the team name and its roster name. A running teammate reads the mailbox on its next round."`

**命名裁量（可否决，改名为纯文案级调整）**：`Teammate` 与 `Agent` 形成「两个 worker 启动工具」的对仗（备选 `SpawnTeammate`）；`TeamMessage` 归入团队 `Team*` 前缀族（备选 `TeamSendMessage`）；`SendMessage` 留给子代理侧（其 schema 是较简的一支）。

**`team.enabled` 快照**：v2 后**只有 team 插件读取**（门控自己的四个工具）；subagent 插件不再读取任何特性开关，`inject` 去掉 `FeatureFlagSdk`。v1 标注的「两插件分别快照的翻转窗口」问题**不复存在**。

### 4.5 模块迁移映射与公共适配器 crate

**公共 crate `agent-task-jobs-adapter`（`crates/common/task-jobs-adapter/`）**：内容是现 `src/ports/task_jobs.rs` 的 `TaskJobsRuntime`（`TaskRuntimePort` → `TaskJobs` 登记簿的适配器，约 372 行，含取消融合、输出模式、停止语义等刻意取舍）及其单元测试。依赖 `subagent-contracts`（端口类型）+ `task-jobs-contracts`（登记簿类型）；两插件以 path 依赖引入（写法照 `agent-plugin-http`）。**为什么提取而不是复制**：两插件全量使用同一份非平凡映射逻辑，复制会漂移；**为什么放 `crates/common/` 而不是契约**：它是有状态实现，契约 crate 只放类型与端口；**先例**：`agent-plugin-http`（common）依赖 `core-openapi`（contracts），插件以 path 依赖 common。`ports/session_worktree.rs`（`SubagentWorkspacePort` 适配器）只有 subagent 使用，留在 subagent crate。

**subagent crate**

| 来处（agent-coordination/src） | 去处 | 说明 |
|---|---|---|
| `subagent/**`（definition、dispatch、execution/forms、result、recovery、coordinator、types） | `src/subagent/**` | 原样迁移；`crate::team::lock` 改用本 crate的 `lock` |
| `ports/{mod,session_worktree}.rs` | `src/ports/**` | `task_jobs.rs` 移入公共 crate；`TaskJobsRuntime` 的 import 改指 `agent_task_jobs_adapter` |
| `tools/{mod,agent_tool}.rs` | `src/tools/**` | `agent_tool` 删团队分支、`team_enabled` 参数与 `FeatureDisabled` 拒绝；`AGENT_TOOL` 常量与 `subagent::definition` 的禁用名单同步注释保留 |
| `tools/message_tool.rs` 的子代理路径 | `src/tools/message_tool.rs` | 输入收窄（去 `team_name`/`sender`），注册恒开 |
| `http/{mod,recovery}.rs` 的恢复部分 | `src/http/**` | 2 条恢复路由的常量、注册与 `HttpServices`（仅 subagent 端口） |
| `admission.rs` | `src/admission.rs` | `owns` 收窄为 `owns_subagent`；`identity_conflict` 原样复制 |
| `config.rs` | `src/config.rs` | `SubagentConfig { tool_authority, gates }`；`GateSettings` 与三个环境变量读取原样 |
| `context.rs`、`error.rs`、`descriptor.rs`、`env_access.rs`、`plugin/**` | 同名 | `env_access` 只声明三个门控变量；`plugin/public_events.rs` 不迁移（归 team）；`inject` 无 `FeatureFlagSdk` |

**agent-team crate**

| 来处 | 去处 | 说明 |
|---|---|---|
| `team/**` | `src/team/**` | 原样迁移；`use crate::subagent::{permission_mode, truncate_tail, WAKEUP_SUMMARY_MAX_CHARS}` 改用本 crate `util` 模块的副本 |
| `tools/team_tools.rs` | `src/tools/team_tools.rs` | `TeamCreate`/`TeamDelete` 原样 |
| `tools/agent_tool.rs` 的团队分支 | `src/tools/teammate_tool.rs`（新文件） | 提取为 `Teammate` 工具：解析 `member_name`+`prompt` → `CreateMemberRequest`（其余字段照现状 `None`/`false`）→ 载荷与错误映射沿用 |
| `tools/message_tool.rs` 的团队路径 | `src/tools/team_message_tool.rs`（新文件） | 提取为 `TeamMessage`：`team_name` 必填、`sender` 保留、邮箱路径原样 |
| `http/{mod,team}.rs` | `src/http/**` | 5 条团队路由、`HttpServices { team, archive }`、`leader_caller` 铸造 `CallerContext`（类型来自 `subagent-contracts` 根模块） |
| `plugin/public_events.rs` | `src/plugin/public_events.rs` | 5 条 `team.*` 公开事件映射 |
| `admission.rs` | `src/admission.rs` | `owns` 收窄为 `owns_team`（`TEAM_SOURCE` 或 `EXTRA_TEAM` 键）；`identity_conflict` 原样复制 |
| `config.rs` | `src/config.rs` | `AgentTeamConfig { tool_authority, teams_root }`（绝对路径校验保留） |
| `context.rs`、`error.rs`、`descriptor.rs`、`env_access.rs`、`plugin/**` | 同名 | `env_access` 只声明 `TMUX`、`TERM_PROGRAM` |

**依赖方向（无环）**：`agent-team-contracts` → `subagent-contracts`；`agent-task-jobs-adapter` → `subagent-contracts` + `task-jobs-contracts`；两插件 → 各自契约 + 公共适配器；插件之间**零依赖**。

**共享小件的处置（复制 + 单测钉行为，不建共享 crate）**：

| 件 | 处置 |
|---|---|
| `lock`（`team/mod.rs` 的中毒锁恢复） | 两侧各留一份 `pub(crate) fn lock` |
| `truncate_tail` + `WAKEUP_SUMMARY_MAX_CHARS` | 复制到 agent-team 的 `util`；两侧单测断言相同输入输出 |
| `subagent::execution::session::permission_mode` | 若等价逻辑已在 `context-management-contracts`（`parse_permission_mode`）则改引用；否则复制到 agent-team `util` 并单测钉住 |
| `context.rs` 的 `CallerView` | 两侧各一份（工具取可信调用方的适配，几十行） |
| `identity_conflict` | 两侧各一份；两侧 `tests/unit/admission.rs` 用**同一组用例**钉住逐字段一致（防漂移） |

**随插件走的既有监听器 / 后台件**：`SubagentProgress` 的两个全局监听器归 subagent；`SessionClosedEvent`/`SessionDeletedEvent` 团队收尾监听、启动期孤儿回收任务、`TeamEventSink`、静态段与两个 Mapper 归 team；在途 `Activations` 表归 subagent，`MemberLedger` 归 team；各自持有独立的代次取消令牌与 `defer`。两插件各构造一份 `TaskJobsRuntime`（同一 `TaskJobsService` 的 registry，适配器无内部可变状态、可克隆）。

### 4.6 admission（实例身份守护）

- 每插件各自实现 `owns_subagent` / `owns_team`（判据不相交：`source == subagent SOURCE` vs `TEAM_SOURCE`/`EXTRA_TEAM`），并各自在 `apply` 注册一条 `AgentInputAdmissionWaterfall` 监听器。两条监听器守护不相交的人群，各自只对自己的 `owns_*` 拒绝 `AgentOptionsConflict`，其余放行——语义与现状等价（现状单监听器做 OR）。
- `identity_conflict` 是纯函数，两侧各一份；两侧 `tests/unit/admission.rs` 用同一组用例钉住逐字段一致（防漂移）。
- `bootstrap/src/service/agent_kernel/runtime_facade.rs` 的调用点改为 `subagent::admission::owns(current) || agent_team::admission::owns(current)`，`identity_conflict` 取 subagent 侧导出。bootstrap 是宿主，允许生产依赖两个插件 crate（现状就依赖 `codeagent-plugin-agent-coordination`）。

### 4.7 装配（bootstrap）

挂载顺序（替换 `mount_agent_coordination` 的位置，`runtime_plugins.rs`）：

```
mount_permissions → mount_session_revert → task-list
→ mount_subagent        // 发布两个服务槽；注册 Agent + SendMessage；2 条恢复路由；进度监听
→ mount_agent_team               // 预挂期 reconcile_in_process_members（原孤儿成员对账，归 team）
                                 //   注册 TeamCreate/Teammate/TeamMessage/TeamDelete（开关门控）、
                                 //   5 条团队路由、附件、事件映射、孤儿回收
→ mount_session_controller       // SubagentMetadataService 可选依赖，顺序约束保持
→ refreeze_kernel_catalog        // 位置不变：全部协同工具注册之后再重冻
→ extension_sidecar
```

- **两插件之间没有任何装配顺序约束**（零相互依赖）；仍固定上述顺序，满足「subagent 先于 session-controller」与「重冻在全部工具注册之后」两个既有约束。
- **宿主可以不挂载 agent_team**：此时 `Agent`/`SendMessage` 照常注册与执行、团队工具与团队 REST 不存在、host_activity 的团队摘要按服务缺席降级。bootstrap 默认挂载是**产品选择**，本次维持现状（默认挂载 + `team.enabled` 开关，仅显式关闭才算关）；「可选装配、砍开关」的替代形态见 Phase 2 目标的收编裁决，本次不采用。重冻机制与挂载选择无关地保留：它由**全部协同工具晚于内核固定目录注册**驱动（`Agent` 也在其中），不是团队工具专属成本。
- 两个 mount 各自保留现状的**完整**容错口径：工具运行时**或** `FileSystemService` 缺席都记 WARN 并跳过对应插件。注意 fs 不是 team 专属条件——subagent 侧的派发台账与元数据同样落盘（`LedgerStoreLayer` / `MetadataStoreLayer` 都拿 `fs` 构造），两侧 `inject` 都把它声明为必需；fs 缺席的宿主两侧都不挂载，等价于现状「整个协同插件不挂」。已在册检查分别对各自服务槽做。
- `default_plan.rs`：现有 `service::<AgentCoordinationService>(Batch::Orchestration)` 条目拆成两条——subagent 条目 `provides(SubagentService::NAME).provides(SubagentMetadataService::NAME)`，team 条目 `provides(AgentTeamService::NAME)`；`requires` 清单按各插件 `inject` 实际声明拆分（实施时逐项核对，不得照抄旧清单；subagent 侧**无** `FeatureFlagSdk`）。
- `host_activity.rs`：`teams: Option<Arc<AgentTeamService>>`（只取团队摘要）。
- `serving.rs` / `runtime_plugins.rs` / `runtime_facade.rs` / `observability.rs`（日志过滤器改列两个新 target）：见 §5 清单。
- 环境声明拆分后，`EnvironmentRegistry::catalog()` 里三个门控变量的声明者变为 `subagent`、`TMUX`/`TERM_PROGRAM` 变为 `agent_team`；`legacy_plugin_environment.json` 无 agent-coordination 条目，无需改动。

### 4.8 门禁与清单

1. `contracts/core-plugins.json`：删 `agent_coordination` 条目，新增两条 mvp 条目（§4.1 的 id/domain/directory/package）。
2. `python -B scripts/generate_core_plugin_catalog.py` 重新生成 `core-plugin-catalog`（`descriptor.rs` 用 `find("subagent")` / `find("agent_team")`）。
3. `scripts/check_ssot_layout.py`：`baseline_count` 30 → 29（`agent_coordination` 离开评审基线），新增 `AGENT_COORDINATION_SPLIT_DESIGN_ADDITIONS={"subagent","agent_team"}` 并入 `ALL_DESIGN_ADDITIONS`；reserved 数保持 4（两个新条目都是 mvp）。同时核对 JSON 的 `required_directories` 是否需要登记新目录。
4. `scripts/check_plugin_boundaries.py`：不改规则本体；跑通验证（插件 → 契约、插件 → `crates/common` path 依赖均有先例，合法）。
5. `python -B scripts/check_test_layout.py`：两个新插件 crate 与公共适配器 crate 的测试布局合规。
6. 根 `Cargo.toml`：members 增 `crates/common/task-jobs-adapter` 并替换插件/契约为四个新路径；`[workspace.dependencies]` 删 `agent-coordination-contracts`，增两个新契约（公共适配器按 `agent-plugin-http` 先例走 path 依赖，不入表）。

## 5. 消费方迁移清单（逐文件）

| 文件 | 改动 |
|---|---|
| `crates/core/contracts/skill-command-contracts/{Cargo.toml, src/subtask.rs}` | 依赖改 `subagent-contracts`；`AgentCoordinationService` → `SubagentService`；`AgentCoordinationError` → `SubagentError`（`SubtaskError` 自有变体，外部消费方 command/skill-management 不受影响） |
| `crates/core/plugins/tools-and-extensions/hook-management/{Cargo.toml, src/plugin.rs, src/plugin/agent.rs, tests/unit/plugin/agent.rs}` | 同上换 import 与槽类型；`lease_visible::<SubagentService>` + `s.subagent.dispatch(..)` 形状不变 |
| `crates/core/plugins/session-controller/{Cargo.toml, src/plugin.rs, src/api/session_children.rs, tests/plugin.rs}` | `SubagentMetadataService` 与 subagent 元数据类型改从 `subagent-contracts` import；错误类型换名 |
| `crates/core/bootstrap/{Cargo.toml, src/service/{runtime_plugins,default_plan,host_activity,serving}.rs, src/service/agent_kernel/runtime_facade.rs, src/observability.rs}` | §4.7 所列；Cargo 依赖换两个新插件 + 两个新契约 |
| `crates/core/bootstrap/tests/{model_catalog.rs, sdv_runtime_facade_coordination.rs, session_attachment_injection.rs, integration/agent_coordination_startup.rs, integration.rs（模块声明）, unit/observability/tests.rs（LOG_TARGET）, unit/service/host_activity.rs（TeamSummary）, support/kernel_coordination.rs}` | import 与类型迁移；`agent_coordination_startup.rs` 断言启动期工具名集合——默认 flag 打开时从 4 个改为 6 个；拆分后端到端行为用例归这里复验 |
| 其余 grep 命中 `agent_coordination_contracts` / `codeagent_plugin_agent_coordination` 的文件 | 随迁移清零（验收标准见 §8） |

## 6. 测试拆分

| 现测试 | 去处 |
|---|---|
| `tests/contract.rs`、`tests/subagent.rs`、`tests/subagent_lifecycle.rs`、`tests/unit/{admission,error,ports,subagent}/**` | subagent crate（同名）；`tests/unit/ports/task_jobs/**` 随适配器移入公共 crate |
| `agent-coordination-contracts/tests/`（9 个文件：service_slot、subagent_api、subagent_types、team_api、team_types、team_events、ports、approval、errors） | 按归属迁入两个新契约 crate；`service_slot.rs` 重写为两个新槽的形状断言；team 侧另补 `tests/contract.rs`（SSOT 五件套之一） |
| `tests/team_*.rs`（archive、context、coordinator、mailbox、members、recovery、shutdown）、`tests/unit/{team,plugin/public_events}/**` | agent-team crate |
| `tests/plugin.rs`（大集成套件） | 按用例拆两侧；**跨插件用例**（同一 Cordis 目录同时挂两个插件：`Agent` 派发 + `Teammate` 派生并存、会话销毁收尾与子代理元数据并存）归 **agent-team 的 `tests/plugin.rs`**，以 dev-dependency 挂真实 subagent 插件（插件间 dev-dep 有先例：mcp → subagent-management） |
| `tests/tools.rs` | 派发分支用例归 subagent；`Teammate`/`TeamMessage`/`TeamCreate`/`TeamDelete` 用例归 team（原团队分支断言迁移到新工具名下，载荷与错误码断言不变） |
| `tests/http_routes.rs` | 恢复路由用例归 subagent；团队路由用例归 team |
| `tests/support/**`（12 个夹具） | 按消费方拆；`cordis.rs` / `fake_services.rs` / `fake_task_jobs.rs` 等共享夹具两侧各持所需副本；team 侧跨插件用例优先挂真实 subagent 插件而非假端口 |
| `tests/unit/admission.rs` | 两侧各一份，共享同一组断言（§4.6 防漂移） |
| **新增断言（工具面）** | flag 关闭：目录里只有 `Agent` + `SendMessage`（现状只有 `Agent`——子代理消息恒开是 v2 有意变化）；flag 打开：6 个工具齐备；**装配隔离**：只挂 subagent（不挂 agent_team）时 `Agent`/`SendMessage` 正常注册与派发、团队工具与团队 REST 不存在；`Agent` schema 校验拒绝 `team_name`/`member_name`（`deny_unknown_fields`）；`Teammate`/`TeamMessage` 的成功载荷、固定文案与错误码沿用原分支；C-3：`tools_for` 白名单只自动补 `Agent`，`deny: ["Agent"]` 不隐含 `Teammate` |

## 7. 文档更新

| 文档 | 改动 |
|---|---|
| `docs/plugin-boundaries.md` | 修正过时的 `agent_coordination` 行（当前还写「仅预留契约」）为两条新行；§L2 段落与 `session_controller` 行里「agent-coordination 发布」的表述换新插件名 |
| `docs/execution-and-scheduling/agent_coordination/team/01-overview.md`、`team/08-project-structure.md` | 以「2026-12-16 修订」注明拆分落地：单 crate 裁决被本设计取代；「二者共用同一个 Agent 工具」的表述改为 `Agent`/`Teammate` 各自归属；两包形态按 subagent/team 轴落地（非 Task/Collaboration 轴，后者仍为目标态表述） |
| `docs/execution-and-scheduling/agent_coordination/subagent/{01-overview,05-components,08-interfaces,10-observability,12-external-dependencies}.md` | 契约 crate 名、服务名、日志 target、目录与工具面表述更新 |
| `docs/execution-and-scheduling/agent_coordination/team/12-interfaces.md` | 工具清单从 3 个团队工具改为 4 个（`TeamCreate`/`Teammate`/`TeamMessage`/`TeamDelete`） |
| `docs/execution-and-scheduling/agent-runtime-design.md`、`goal-design.md`、`background-jobs-design.md`、`agent-loop/08-report-and-invariants.md` | 引用路径与日志 target 顺带修正 |
| `docs/superpowers/specs/2026-12-07-agent-coordination-plugin-design.md` | 头部加修订注指向本设计，不重写历史 |
| `docs/execution-and-scheduling/agent_coordination/{subagent,team}/01-overview.md` | 顶部加「2026-12-16 修订」横幅：本目录旧名（`agent-coordination` crate、`agent-coordination-contracts`、`codeagent.agent.coordination`）已拆为 `subagent` + `agent_team` 两插件，历史章节按存档保留旧名，现状以新契约为准 |
| 设计文档目录 `docs/execution-and-scheduling/agent_coordination/` 其余文件 | **保持不动**（`subagent/`、`team/` 子目录本就对应两侧；未点名文件是带日期的设计存档，旧名不清理，由两个 01-overview 的横幅负责映射） |

## 8. 验证（提交前全绿）

```sh
cargo fmt --all -- --check        # Windows 路径过长报 os error 206 时逐文件 rustfmt --edition 2024 --check
cargo check --workspace --all-targets --locked
cargo test -p subagent-contracts -p agent-team-contracts \
            -p agent-task-jobs-adapter \
            -p codeagent-plugin-subagent -p codeagent-plugin-agent-team
cargo test -p skill-command-contracts -p codeagent-plugin-hook-management \
            -p codeagent-plugin-session-controller
cargo test -p codeagent-core-bootstrap --test sdv_runtime_facade_coordination \
            --test session_attachment_injection
python -B scripts/generate_core_plugin_catalog.py --check
python -B scripts/check_ssot_layout.py
python -B scripts/check_plugin_boundaries.py
python -B scripts/check_test_layout.py
# 残留检查（范围 = 代码与活文档，不是全仓文档）——在下列范围内 grep
#   agent-coordination / agent_coordination / AgentCoordinationService /
#   AgentCoordinationError / codeagent.agent.coordination 必须归零：
#   crates/、contracts/、scripts/、apps/、clients/、根 Cargo.toml，
#   以及 §7 明确点名要改的活文档。
# 历史存档不清理、grep 不要求归零：docs/superpowers/specs|plans 的既有文档、
#   openspec/changes/**、docs/execution-and-scheduling/agent_coordination/ 未被 §7 点名的
#   文件、以及本设计同日收编的 Phase 2 目标附录（2026-12-16-agent-coordination-decoupled-
#   phase2.md——外部提案原文照录，旧名是有意保留的内容）——它们是带日期的设计记录，
#   旧名不清理；两个 01-overview.md 的修订横幅负责把旧名映射到新插件。
```

验收口径：REST（7 条）、`team.*` 事件、`session.children`、hook 只读派发、bootstrap 两个协调集成测试的既有断言不因拆分改写（仅改 import 与装配）；工具面按 §4.4 映射表验证（6/2 个工具、schema 收窄、`Teammate`/`TeamMessage` 继承原分支断言）。

## 9. 风险与缓解

| 风险 | 缓解 |
|---|---|
| 模型可见面变化（schema 收窄 + 新工具）需要提示词与文档同步，遗漏会让模型按旧口径调用 | §7 的文档清单 + 仓内 grep「共用同一个 Agent 工具」「SendMessage」的描述性语句同步；`Agent` 的 `deny_unknown_fields` 让旧式调用**显式失败**而非静默错路由 |
| 两插件 defer 不再由单一有序 defer 保证：退役窗口内跨插件观察（如 host_activity 同时取两侧）可能看到一侧已退役 | 与现状「整代退役在途全取消」的可见行为同级；bootstrap 集成用例复验退役路径 |
| 双 admission 监听器叠加 | 判据不相交（§4.6）；两侧单测同断言；bootstrap facade OR 两侧 `owns_*` |
| 错误码兼容 | 全部既有码原样保留、零新增；`FeatureDisabled` 变体保留但工具不再发射（§4.2）；`tools` 错误映射表按归属拆分时逐码核对 |
| 公共适配器 crate 破坏门禁或 SSOT | 走 `agent-plugin-http` 的既有形态（path 依赖、`crates/common/`、不入插件清单）；提交前三个门禁全绿 |
| SSOT 基线改动（30→29 + 新增集）写错导致门禁误绿/误红 | 改后跑 `check_ssot_layout.py` 并核对输出行（N=旧 N+1、M=旧 M+1、reserved=4） |
| 契约 crate 循环依赖 | 方向唯一：`agent-team-contracts` → `subagent-contracts`；`agent-task-jobs-adapter` → 契约；插件 → 契约 + 适配器；插件之间零依赖 |

## 10. 已知问题与 Phase 2 目标

**已知问题（本拆分不改变，登记备查）**：

- **leader 唤醒依赖冻结选项**：成员一轮结算后唤醒 leader，用的是建队时登记的冻结 `AgentOptions` 对同一会话再提交一次输入；登记缺失时只记 WARN 并跳过唤醒，逐字段不一致时 `run_agent` 以 `AgentOptionsConflict` 拒绝（见 [team/01-overview.md](../../execution-and-scheduling/agent_coordination/team/01-overview.md) 的唤醒链路段）。后果是成员汇报可能滞留邮箱，直到用户下次驱动 leader。Phase 2 的解法（唤醒改经 `SubagentService::send` 提交输入，不再比较冻结参数）可根治；本次保持行为等价，不修。

**Phase 2 目标**（收编自 2026-12-16 外部提案，未实施）：[2026-12-16-agent-coordination-decoupled-phase2.md](2026-12-16-agent-coordination-decoupled-phase2.md)。要点与裁决：

- **成员改为经 `SubagentService` 的 `persistent` 派发**（agent_team 不再直连运行时与会话服务）：Phase 2 的核心重构。它会重建 team→subagent 服务依赖并重写 team 的生命周期层——与本次「零跨插件调用」的有意取舍**方向相反**，因此独立成期、不并入本次拆分；本次拆分保留的 `SubagentService` 槽与模块化团队层不阻塞它。
- 随 Phase 2 评估：`list_sessions_by_meta` 基础层扩展、`subagent.*` 事件族与完成通知推入父会话、`SubagentService`/`DispatchRecord` 契约重设计、元数据身份标注。
- **「基础层无业务词汇」是长期方向而非近期验收**（2026-12-16 实测）：session-management 源码有 115 处 subagent/team 词汇（`subagents/` 转录目录布局是既定存储契约、`teammate_mailbox`/`team_context` 附件名、`teamName` 编码位等），task-jobs 干净，agent-runtime 6 处。
- 外部提案的工具面（五工具、`Agent` 参数简化、无子代理消息工具）与可选装配**不采纳**：Phase 1 已按 2026-12-16 用户决策定为六工具与默认挂载+开关；Phase 2 若重开这两项需重新评审。

## 11. 留给实施者的决策（不改变本设计的形状）

1. 两个新契约 crate 与插件 crate 的 `Cargo.toml` 依赖版本写法，照 `subagent-management-contracts` / 现契约的既有写法；公共适配器照 `agent-plugin-http` 的 path 写法。
2. `default_plan.rs` 两条目的 `requires` 逐项清单：按两侧 `inject` 实际声明核对（`ModelSelector`、`SessionForkService` 归 subagent；`ContextAttachmentsService`、`PendingPermissionAsksService`、`PublicEventMappingService`、`LaunchContextService`、`FeatureFlagSdk` 归 team）。
3. `permission_mode` 复制还是改用 `context-management-contracts` 的既有解析：以等价单测裁决（§4.5）。
4. 测试夹具拆分的粒度（哪些假服务两侧都需要、哪些只挂真实插件）：以「跨插件用例挂真实插件」为优先原则。
5. `Teammate` 是否顺带暴露 `CreateMemberRequest` 已支持的 `model`/`permission_mode` 可选入参：默认**不**暴露（与原 `Agent` 团队分支逐字段一致，`None`/`false`）；暴露属于后续 additive 变更。
6. 迁移**不做**旧契约 crate 的 re-export 过渡（外部提案迁移步骤的做法）：全部消费方都在仓内，一次改完的硬切换更干净；分步可编译性由第 7 条的顺序保证。
7. 实施顺序建议：契约两 crate → 公共适配器 crate → subagent 插件 → team 插件 → bootstrap 与消费方 → 门禁与文档 → 删旧 crate。每步 `cargo check -p …` 可独立验证。
