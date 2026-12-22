//! 成员生命周期层：建成员会话 → 绑身份 → 受理一轮工作 → 登记任务 → 登记台账，以及轮次结算、
//! 状态迁移与 leader 唤醒。
//!
//! # 一轮工作的固定步骤
//!
//! [`MemberLifecycle::spawn`] 按顺序完成下列步骤，每一步失败都在那一步返回：
//!
//! 1. **先问台账是否已关闭或代次是否已取消**：代次退出之后不再建会话、不再提交输入，避免为一次
//!    必然被拒的轮次留下无人监控的运行。关闭与取消分开回答：关闭是 [`AgentTeamError::
//!     Internal`]（`the member ledger is closed`），取消是 [`AgentTeamError::Cancelled`]。
//! 2. **读档案**：档案是团队标识（`team_id`）与成员在册的唯一事实源，归属指针里的 `team_id`
//!    只能从它来。读不到就是 [`AgentTeamError::TeamNotFound`]。
//! 3. **建成员会话**：`session_id = member_agent_id`（成员的代理标识就是它的会话标识）、
//!    `parent_session_id = 调用方（leader）会话`、`agent = "teammate"`，权限模式按成员行里的
//!    `permission_mode` 名映射；`cwd` 不覆写，跟随父会话/宿主默认（成员与 leader 共用目录）。
//!    **成员行的 `cwd` 与 `initial_task` 在这里有意不参与**：成员与 leader 共用目录是本期约定
//!    （`cwd` 由父会话决定），初始任务由本轮的 `prompt.text` 承载（每轮都可以不同）。两者都不
//!    回写会话，名册与会话因此**可以**不同，后续读会话不要反推这两项。
//! 4. **绑身份**：往成员会话写 [`MembershipPointer`]（角色 `member`，颜色取成员行的分配结果）。
//!    指针只是"这个会话是谁"的**位置**，成员在不在册仍由档案回答，因此顺序必须是先有档案、后写
//!    指针（见身份层模块文档）；调用方（协调器）必须在第一轮结算之前把成员行写进档案，否则
//!    结算时会读不到这个成员。
//! 5. **受理一轮工作**：`run_agent`（`steer: None`，交互式语义取自进程的启动上下文）返回受理回执，
//!    提交标识在这一步拿到。
//! 6. **登记这一轮的任务并登记台账**：任务运行时可用时先为**本轮**登记一条任务，然后把
//!    "等终态 → 结算"编成 [`SettleFuture`] 交给 [`MemberLedger`]。返回时轮次仍在后台推进——
//!    `spawn` 的返回值只是**受理**，不是完成。任务登记的取舍见下节。
//!
//! 第 4、5 步失败时会话已经建好、指针可能已经写好：失败路径会尽力 `unbind` 指针（`bind` 自己
//! 失败时同样尝试一次，幂等），**不**关闭也不删除会话——本层没有对应的清理动作，成员终止与代次
//! 退出才是会话的收场路径。注意由此留下一个陷阱：会话标识就是成员代理标识，用同一个标识重试
//! 会撞上 `AlreadyExists`；重试必须换一个新的成员代理标识（协调器的职责）。
//!
//! 返回的 [`MemberInfo`] 只带定位成员所需的最小字段；`task_id` 是**本轮**登记的任务编号（任务
//! 运行时不可用时为 `None`），同一编号也写回名册的 [`Member::task_id`]——终止路径按名册里的编号
//! 请求 `stop`（见下节）。
//!
//! # 任务登记与结算：每轮一条任务
//!
//! 团队成员的**一轮工作**在任务登记簿里登记为**一条任务**（`kind = LocalAgent`，归属
//! `owner_session_id` / `root_session_id` = leader 会话、`parent_session_id = Some(leader 会话)`，
//! `counts_as_subagent = false`）。按轮登记而不是按成员终身登记，理由与设计 §7.3 的"成员轮次"
//! 口径一致：`task.*` 事件的粒度就是一轮工作，结算语义（完成 / 失败）也是每一轮各自的；成员的
//! 多轮工作因此各自有独立的终态与输出摘要。[`Member::task_id`] 与 [`MemberInfo::task_id`] 暴露
//! **最近一轮**的编号。
//!
//! 登记时机固定为"`run_agent` 已受理之后、`running` 事件与台账登记之前"：
//!
//! - **端口不可用**：完全保持降级行为——不调用 `register`、`task_id` 恒为 `None`、不产生任何
//!   `task.*` 事件；成员轮次仍由成员台账推进。
//! - **端口可用但登记失败**：只记一条 WARN，`task_id` 按 `None` 处理并继续。运行已经受理，插件
//!   没有"同步形态"可以回退；为了登记失败而放弃监控会让这一轮永远无人结算。这里不伪造任务编号。
//! - **编号写回名册失败**：同样只记 WARN；返回值仍带这个编号（本轮结算不受影响），只是终止路径
//!   从名册读不到它、无法请求 `stop`（恢复路径会把它当作没有可停止的任务）。
//! - **台账拒绝登记**（`MemberLedger::spawn` 失败 = 台账已关闭）：这一轮根本没有监控任务，因此
//!   登记成功后立刻按 `CancelOrigin::Shutdown` 请求一次 `stop`；不 `finish`——取消不是执行失败，
//!   也没有第二个结算方会碰到它。
//!
//! 正常的任务结算只发生在成员台账的结算 future 里（**唯一的结算方**）：`Completed` 与 `Stopped`
//! 结算成 `TaskTerminalStatus::Completed`（被预算或调用方停下的轮次也完成了它的工作，不是执行
//! 失败），`Failed` / `Interrupted` / 未执行 / 等待出错一律结算成 `Failed`；摘要取本轮回复（截断
//! 后），用量取运行报告里的 [`UsageSummary`]。任务结算先于名册结算：名册或邮箱写失败时任务不能
//! 悬在 `Running`。
//!
//! **被取消的轮次不结算**：三条取消路径都在 `finish` 之前结束这一轮——成员终止（`cancel_member`）
//! 由 `ShutdownCoordinator` 在取消之后按名册编号 `stop(CancelOrigin::Parent)`；代次退出与台账
//! drain（`generation` / `rounds` 令牌）由 [`MemberLedger`] 在丢弃结算 future 之前
//! `stop(CancelOrigin::Shutdown)`。因此取消路径上的任务终态由 `stop` 产生，不会停在 `Running`。
//!
//! 结算与取消真的撞在一起时（取消落在结算已经开始的窗口），`finish` 可能已经发出。登记簿的
//! **首个终态生效**让两种顺序都收敛：`finish` 先到则记录是 `Completed`/`Failed`，`stop` 不再改写
//! 它；`stop` 先到则记录是 `Stopped`，`finish` 不再改写它。两种情况都不会回到 `Running`；`finish`
//! 的返回值被丢弃，本层不据此改写任何名册状态。
//!
//! # `running` 事件先于台账登记（已知不对称）
//!
//! `run_agent` 受理之后、登记台账之前发 `team.member.status.changed(running)`：结算 future 尚不
//! 存在，事件顺序因此必然是 `running` → `idle`。代价是登记失败（代次恰在此刻退出）时事件流会留下
//! 一条没有 `idle` 的 `running`。这里接受这个不对称：受理是已经成立的事实，台账登记失败只记 WARN、
//! 没有可重试的接收方，也不该为了事件顺序把已受理的轮次说成没发生。
//!
//! # 成员会话与实例的选项必须逐字段稳定
//!
//! `AgentOptions` 参与同一实例的复用比较，同一会话的后续提交必须逐字段一致，否则运行时返回
//! `AgentError::AgentOptionsConflict`。因此本层把成员的选项按"一次性冻结"的方式拼出来：
//!
//! - `agent_type` 固定 `teammate`，`source` 固定 `team`；
//! - `system_prompt` 是**固定的一句团队提示**（`TEAM_SYSTEM_PROMPT`），不是成员任务：初始任务
//!   走本轮的 `prompt.text`，系统提示只描述"你是团队成员"；
//! - `extras` 是四键冻结快照：`codeagent.team.name` / `.member` / `.color` / `.role`。取值口径与
//!   身份层 [`cross_check`](super::identity::cross_check) 的比较口径**逐项一致**：`.name` 是成员
//!   名，`.member` 是成员**标识**（不是名字），`.color` 与 `.role` 按 JSON 取值（没有颜色时是
//!   显式 `null`，不是缺键）。
//!
//! 改身份（成员名、颜色、角色）只能 `dispose` 之后按新的 `AgentOptions` 重建实例，本层不提供
//! "原地改 extras"的路径。
//!
//! # 结算：成功路径上恰好一条 idle 汇报
//!
//! 结算 future 等 `wait_submission`，然后按终态分流：
//!
//! | 终态 | 档案 | idle 汇报的 `completion` | 摘要 |
//! |---|---|---|---|
//! | `Executed(Completed)` | 成员置 `idle` | `completed` | 回复正文（截断到 [`WAKEUP_SUMMARY_MAX_CHARS`]） |
//! | `Executed(Stopped)` | 成员置 `idle` | `stopped` | 同上 |
//! | `Executed(Interrupted)` / `Executed(Failed)` | 成员置 `idle` | `failed` | 无，`failure_reason` 给稳定说明 |
//! | `CancelledBeforeStart` / `NotProcessed(_)` | 成员置 `idle` | `failed` | 无，`failure_reason` 给稳定说明 |
//! | `wait_submission` 返回错误 | 成员置 `idle` | `failed` | 无，`failure_reason` 给上游稳定错误码 |
//!
//! 两个取舍要说清楚：
//!
//! - **失败也把成员置 `idle`**：档案三态里没有"失败"。一条失败的轮次结束后成员实例仍然在、也
//!   可以被 leader 再次唤醒（下一轮就是新的 `run_agent`），因此名册上唯一准确的取值是 `idle`；
//!   失败这件事由汇报的 `completion`/`failure_reason` 表达，不冒充一个不存在的状态。
//! - **`Stopped` 不报成 `completed`**：被预算或调用方停下的轮次没有做完，契约里也有 `stopped`
//!   这个取值；把它报成完成会让 leader 误以为工作已经交付。
//!
//! 结算的顺序固定：名册状态写入（见下节的 CAS 重试）→ 发 `team.member.status.changed(idle)` →
//! 邮箱追加一条 → 必要时唤醒 leader。事件**紧跟名册**而不是跟在汇报之后：汇报写失败时这一轮也结束
//! 了、没有重试机会，事件若排在汇报之后，下游会永远停在 `running`。"恰好一条汇报"只对**成功写进
//! 邮箱**的一轮成立：邮箱写入失败时名册已经是 `idle` 而汇报条数为零，这一轮只留下一条 WARN（结算
//! 没有接收方）；这是有意的取舍——先写名册再写汇报，宁可少一条汇报也不让"汇报说空闲、名册说运行
//! 中"。
//!
//! 档案与汇报落盘之后，唤醒失败只记一条 WARN（汇报还在邮箱里，leader 下一轮会读到），不把一次
//! 已经完成的结算改写成失败；直接调 [`MemberLifecycle::wake_leader`] 的调用方仍然拿到错误（见下）。
//!
//! **被取消的轮次通常不结算**：取消会把结算 future 丢弃（见 [`super::members`] 的模块文档），
//! 但取消可能正好落在结算已经开始的窗口里——那时会留下**部分结算**（例如名册已置 `idle`、汇报
//! 没写）。本层不承诺"取消之后磁盘上什么都没有"，只承诺"取消之后不再有新的推进"。
//!
//! # 名册状态按 CAS 重试
//!
//! [`TeamArchive::save`] 在版本不一致时按**磁盘优先**合并并返回
//! `Ok`：它不会因为"我读到的版本过期了"而失败，而是把调用方的成员表换成磁盘上的。因此"读档案 →
//! 改一行 → save"这条朴素写法会**静默丢写**（两个成员同时结算、或结算撞上名册写者时，后来的那个
//! 写入被合并掉，名册停在 `running` 而汇报却说成员空闲）。`write_member_status` 因此做完整循环：
//! 读 → 改目标成员 → 带读到的 revision 写 → **重新读并确认该成员的状态确实是目标值**；不一致就
//! 重试，最多 3 次，仍然不一致报 `Internal { detail: "the member roster changed concurrently" }`。
//!
//! # 唤醒 leader：服务调用，不是事件订阅
//!
//! 判定顺序固定为：按**团队名**读档案 → 档案里的 `leader_session` → `runtime.status(leader_session)`
//! → 只接受 `VisibilityStatus::Idle` → `mailbox.pending(team, leader_session, "leader",
//! WAKE_SCAN_LIMIT)` 的这批未读里**至少有一条**是可唤醒的消息 → 对 leader 会话
//! `run_agent(steer: Some(true))`。五步缺一不可，且每一步都是"不满足就返回 `false`"而不是报错：
//!
//! - **不订阅团队自己 emit 的事件**：Cordis 事件是进程内广播，团队既是发送方又是唯一接收方，
//!   订阅自己发出的事件是自环，也解决不了"leader 已经空闲、没人再 emit"的启动问题。
//! - **leader 忙就不唤醒**：它本轮已经排空过邮箱，下一轮还会排空，"不唤醒"不等于"丢汇报"。
//! - **团队与 leader 会话都由档案回答**（裁决 96）：`wake_leader` 的团队名来自调用方（结算路径
//!   手里就有名册），leader 会话由 `TeamArchive::load(team_name) → leader_session` 给出。档案没记
//!   `leader_session`（旧档案/建队未完成）时没有可唤醒的会话，返回 `false` 并记一条 WARN。
//!   **唤醒路径不读归属指针**：`codeagent.team`/`membership` 指针是**成员**身份的唯一来路（成员
//!   会话反查团队、投递归属校验），leader 是主会话本身、不写这条指针——把唤醒建在指针上等于要求
//!   宿主先写一条本不需要的身份事实。
//! - **只对普通汇报唤醒**：`idle_report` 与有正文的纯文本算普通汇报；其余结构化协议消息
//!   （`close_request`、`close_rejection`、`task_assignment`、`rule_update`、
//!   `mode_set_request`）走各自的处理器，不参与唤醒。判据是"这批未读里任意一条可唤醒"，而不是
//!   "第一条可唤醒"：因为邮箱按时间序返回，更早的协议消息会排在汇报前面，只看第一条会让一次真实的
//!   空闲汇报永远唤不醒 leader。**发送者不做过滤**：leader 的邮箱本来只收团队成员的投递
//!   （`Mailbox::append` 的发送者是成员名），本期没有跨团队写入方；协调器因此只应在写进一条普通
//!   空闲汇报之后调 [`MemberLifecycle::wake_leader`]，不要把"唤醒"当成通用的投递通知。
//! - **leader 的选项由协调器提供**：本层无法凭空知道 leader 首轮的 `AgentOptions`（它属于主会话，
//!   由宿主装配），所以 [`MemberLifecycle::wake_leader`] 把选项作为参数，
//!   [`MemberLifecycle::set_leader_options`] 则按**团队名**把它交给结算路径（同一层服务多支团队，
//!   一个无键的槽位会被后一支团队覆盖）。**登记是端口方法而不是实现上的便利**（裁决 95）：
//!   协调器在建队与恢复上下文之后各提供一次，因此"登记没有生产调用方"不再可能出现——登记缺失时
//!   结算不唤醒，只记一条 WARN：汇报留在邮箱里等 leader 下一轮。
//! - **`QueueFull` 降级为"本轮不唤醒"**：leader 的排队输入满了，汇报仍在邮箱里，等它下次空闲再
//!   说；其余错误照实上抛（那是可诊断的上游故障，不是"没必要唤醒"）。
//!
//! # 错误文案
//!
//! 本层不自己翻译上游错误：会话、运行时的失败走 `crate::error` 的**唯一**翻译点；档案、邮箱与
//! 身份层的失败由那些层给出固定文案。会话已经建好之后 `identity.bind` 或 `run_agent` 失败时会
//! `unbind` 指针（尽力而为，失败只记 WARN）：调用方拿到的是错误，不会拿到 [`MemberInfo`]，因此
//! 不会把半成品成员当成可用成员；会话本身的收场由成员终止与代次退出路径负责。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentExtras, AgentId as RuntimeAgentId, AgentOptions, AgentPresenter, LoopOutcome,
    ModelRef, NotProcessedReason, Prompt, RunAgentRequest, RunReport, SubmissionId,
    SubmissionOutcome, UsageSummary, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    CompletionStatus, IdleReason, MailboxEntry, Member, MemberInfo, MemberModel, MemberStatus,
    MembershipPointer, StructuredMessage, TeamManifest, TeamRole,
};
use chrono::{DateTime, Utc};
use context_management_contracts::session::CreateSessionParams;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, SessionId};
use permission_contracts::{
    QuerySessionPermissionMode, SessionModeSwitch, SessionPermissionModeQueryService,
    SessionPermissionModeSwitchService, SwitchSessionPermissionMode,
};
use serde_json::Value;
use subagent_contracts::BoxFuture;
use subagent_contracts::ports::{
    CancelOrigin, TaskHandle, TaskId, TaskKind, TaskRegistration, TaskRuntimePort,
    TaskTerminalResult, TaskTerminalStatus,
};

use super::archive::TeamArchive;
use super::events::TeamEventSink;
use super::history::{TaskHistoryLayer, TaskHistoryOutcome, TaskHistoryRecord};
use super::identity::IdentityResolver;
use super::lock;
use super::mailbox::{Mailbox, NewMailboxEntry};
use super::members::{MemberLedger, MemberRound, SettleFuture, join_rounds, stop_registered_task};
use super::observe;
use super::state::{MemberTrigger, transition};
use crate::util::permission_mode;
use crate::util::{WAKEUP_SUMMARY_MAX_CHARS, truncate_tail};

/// 成员会话的代理类型名，同时写进 `CreateSessionParams.agent` 与 `AgentOptions.agent_type`。
const TEAMMATE_AGENT: &str = "teammate";
/// `AgentOptions.source` 的团队取值：参与实例复用比较，用来区分"团队成员"与其他来源。
pub(crate) const TEAM_SOURCE: &str = "team";
/// 成员的固定系统提示：只描述"你是团队成员"，不给具体任务。
///
/// 具体任务由本轮的 `prompt.text` 携带（每轮都可以不同）；系统提示参与实例复用比较，同一成员
/// 必须一直是同一句，因此它不能包含任何随时间变化的内容。
pub(crate) const TEAM_SYSTEM_PROMPT: &str = "You are a teammate in a multi-agent team. Work only on the task your leader gives you in this turn, then report back with a short summary.";
/// leader 的实例名：leader 是主会话本身，这个值只写进它的冻结选项 `agent_name`。
///
/// 与成员不同，leader 不是名册里的成员行，因此没有成员名可用；宿主首轮装配主会话时也用同一个
/// 固定值，运行时据 `agent_id` 区分实例，`agent_name` 只影响诊断展示。
pub(crate) const LEADER_AGENT_NAME: &str = "team-lead";
/// `extras` 里角色的取值：leader 在契约里的序列化取值（`TeamRole::Leader` 的 `snake_case` 形式）。
pub(crate) const LEADER_ROLE: &str = "leader";
/// 邮箱里 leader 的收件人名：成员汇报与 leader 读信都用它定位邮箱目录。
///
/// 也用于 [`TeamCoordinator::resolve_identity_as`](super::TeamCoordinator::resolve_identity_as)
/// 给 leader 合成的身份：leader 不是名册成员，没有成员名，邮箱收件人就是它的名字来源。
pub(crate) const LEADER_MAILBOX: &str = "leader";
/// `extras` 里团队名的键。
pub(crate) const EXTRA_TEAM: &str = "codeagent.team.name";
/// `extras` 里成员标识的键（取值是成员**标识**，与身份层交叉校验的口径一致）。
const EXTRA_MEMBER: &str = "codeagent.team.member";
/// `extras` 里识别色的键。
const EXTRA_COLOR: &str = "codeagent.team.color";
/// `extras` 里角色的键。
const EXTRA_ROLE: &str = "codeagent.team.role";
/// `extras` 里角色的取值：团队成员在契约里的序列化取值（`TeamRole::Member` 的 `snake_case` 形式）。
///
/// 直接写字面量而不是 `serde_json::to_value(TeamRole::Member)`：取值是编译期常量，与身份层
/// `cross_check` 的比较口径一致由用例钉住。
const MEMBER_ROLE: &str = "member";
/// 唤醒 prompt 的固定首句：只说"读邮箱"，消息体由下一轮的邮箱附件承载。
const WAKE_PROMPT: &str = "A teammate finished a turn. Read your mailbox and decide the next step.";
/// 唤醒前最多检查多少条未读消息。
///
/// 唤醒的判据是"这批未读里**任意一条**是可唤醒的普通汇报"，因此不能只看第一条：更早的协议消息
/// （关闭请求、任务分派之类）会排在汇报前面，只看第一条会让一次真实的空闲汇报永远唤不醒 leader。
/// 上限只用来给读取定一个界（`Mailbox::pending` 每次至多读这么多条）。
///
/// 注意 [`Mailbox::pending`] 按 `(timestamp, sender, seq)` **升序**返回**最早**的未读，而不是最近
/// 的：这段读取覆盖的是"最早的一批未读"。因此如果邮箱里积压了超过这个数的更早的不可唤醒消息（例如
/// 一连串协议消息），更靠后的空闲汇报仍会被挤在这批之外、本轮唤不醒 leader。这是有意的上界：唤醒
/// 只是"尽快让 leader 去看一眼邮箱"，真正排空邮箱仍是 leader 自己的事，调用方不该把唤醒当成可靠的
/// 通知通道。
const WAKE_SCAN_LIMIT: usize = 32;

/// 成员被邮箱消息唤醒时提交的固定 prompt；消息正文仍由 `TurnStart` 附件注入。
const WAKE_MEMBER_PROMPT: &str =
    "Read your mailbox and continue. Do not reply with only an acknowledgment.";
/// 结算时"这一轮没有做完"的固定说明（`Failed` 与兜底共用）：上游错误只保留稳定错误码，不带上游
/// 原文。
const ROUND_FAILED: &str = "the round failed";

/// 成员一轮工作的输入：成员行已由协调器分配好身份与颜色。
///
/// 本层不再规整成员名、不再分配颜色、也不写名单：这些是协调器的职责（名字唯一性、8 色轮转）。
/// 因此这里要求 `member` 是**已经定稿**的成员行（名字、标识、颜色、权限模式、模型都定了）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpawnMember {
    /// 目标团队名；团队档案必须已存在。
    pub team_name: String,
    /// 成员行：本层据此建会话、绑身份、拼 `AgentOptions`。
    pub member: Member,
    /// 这一轮的初始任务说明，作为 `prompt.text` 提交。
    pub task_prompt: String,
    /// 调用方会话，也就是 leader 会话；作为成员会话的父会话，归属校验的来路。
    pub caller_session: SessionId,
    /// 调用方的代理标识；作为成员实例的父代理。
    pub caller_agent: AgentId,
}

/// 成员生命周期端口：派生一轮工作、结算轮次、迁移档案状态、唤醒 leader。
///
/// 四个方法都返回 [`BoxFuture`]，因此实现可以放进 `Arc<dyn MemberLifecycle>`，协调器按 trait
/// 注入它而不依赖 [`LifecycleLayer`] 的具体类型。端口不缓存身份、不缓存档案：每次调用都读当前
/// 状态，因为别的写者（协调器、其他成员、终止路径）随时可能改档案。
pub trait MemberLifecycle: Send + Sync {
    /// 建成员会话 → 绑身份 → 受理一轮工作 → 登记任务 → 登记台账；返回后轮次仍在后台推进。
    ///
    /// 返回值是受理结果，不是轮次结果：成员会话已经建好、身份指针已经写好、输入已经交给运行时，
    /// 但 `wait_submission` 在后台任务里等。调用方要"知道这一轮结束了没有"只能查档案与邮箱
    /// （结算会写这两处），没有同步等待的入口。
    ///
    /// # 错误
    ///
    /// - 台账已关闭（`drain` 之后）：[`AgentTeamError::Internal`]。
    /// - 代次已取消（`signal` 被 cancel）：[`AgentTeamError::Cancelled`]。
    /// - 团队档案不存在：[`AgentTeamError::TeamNotFound`]。
    /// - 建会话失败：会话错误的统一映射（`AlreadyExists` → `Runtime`，`NotFound` →
    ///   `SessionNotFound`）。
    /// - 绑身份或受理失败：身份层/运行时的统一映射；失败路径会尽力撤掉已经写好的归属指针，
    ///   但**不关闭会话**（收场属于成员终止与代次退出路径）。
    fn spawn<'a>(
        &'a self,
        request: SpawnMember,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentTeamError>>;

    /// 轮次结算：档案置 `Idle`、写一条 idle 汇报、必要时唤醒 leader。
    ///
    /// 这就是"结算路径"的公开形态：名册状态按 CAS 循环写入（写后重读确认，见
    /// [`MemberLifecycle::mark_status`]）、邮箱追加一条 `idle_report`（`reason = turn_finished`、
    /// `completion = completed`）、然后按 [`MemberLifecycle::wake_leader`] 的规则尝试唤醒 leader。
    /// **成功路径上**一次结算恰好一条汇报；邮箱写入失败时名册已经是 `idle` 而汇报条数为零（模块
    /// 文档说明了这个取舍）。
    ///
    /// # 错误
    ///
    /// 档案读不出来或写不进去按档案层的错误返回（含并发写导致的三次确认失败）；成员不在册返回
    /// [`AgentTeamError::MemberNotFound`]；邮箱写失败返回
    /// [`AgentTeamError::MailboxWriteFailed`]。名册与汇报都落盘之后唤醒失败**不**让本方法
    /// 失败（只记一条 WARN 并返回 `Ok(())`）：结算已经完成，唤醒只是尽力而为。
    fn mark_idle<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
        round_summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>>;

    /// 档案状态迁移（`Running`/`Idle`/`ShutdownRequested`）。
    ///
    /// 只改状态与 `updated_at`，并按读到的 revision 做 CAS 写入；其余字段原样保留。
    ///
    /// 写入不是"读一次、写一次"：见模块文档的"名册状态按 CAS 重试"——版本冲突时档案层按磁盘优先
    /// 合并，所以这里写后重读确认，最多重试 3 次。
    ///
    /// # 错误
    ///
    /// 成员不在册返回 [`AgentTeamError::MemberNotFound`]——**不**隐式新增成员，也不把
    /// "团队不在"说成"成员不在"；团队档案读不出来按档案层的错误返回；三次写入都没能确认时返回
    /// `Internal { detail: "the member roster changed concurrently" }`。
    fn mark_status<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
        status: MemberStatus,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>>;

    /// 一个成员当前活跃的轮次数（成员详情与诊断用）。
    ///
    /// 计数在派生受理时加一、监控任务结束时减一，因此它回答的是"还有几轮在后台推进"，不是
    /// "历史上跑过几轮"。成员不在册或没有在途轮次时返回 0：本方法只读台账，不读档案，也不改变
    /// 任何状态，因此没有错误路径。
    fn running_rounds<'a>(&'a self, team_name: &'a str, member_name: &'a str)
    -> BoxFuture<'a, u32>;

    /// leader 空闲且有未读消息时唤醒它；返回是否唤醒。
    ///
    /// 判定顺序与边界见模块文档的"唤醒 leader"一节：按 `team_name` 读档案取 `leader_session`
    /// （裁决 96，**不读归属指针**）、`status` 不是 `Idle` 不唤醒、这批未读里没有任何一条普通汇报
    /// （`idle_report` / 有正文的纯文本）不唤醒、`run_agent` 撞上 `QueueFull` 降级为不唤醒。更早的
    /// 协议消息**不会**压住之后的汇报：判据是"任意一条可唤醒"，不是"第一条可唤醒"。
    ///
    /// 本方法**不做发送者过滤**，也不判断消息是否过期：leader 的邮箱按布局只收团队成员的投递，
    /// 协调器只应在写进一条普通空闲汇报之后调用它。
    ///
    /// # 错误
    ///
    /// 档案读取、状态查询、邮箱读取与提交输入的上游错误都照实返回（`QueueFull` 除外，它降级为
    /// `Ok(false)`；档案没有 `leader_session` 也降级为 `Ok(false)` 并记一条 WARN）。调用方据此
    /// 区分"没必要唤醒"与"唤醒失败"。
    /// 同进程成员的即时唤醒；分屏成员由各自进程的 watcher 处理。
    ///
    /// 返回 true 表示本轮已提交（状态已转 running 并入台账），false 表示条件不满足
    /// （非空闲、运行时空闲、邮箱为空、leader 会话缺失或队列已满）。
    fn wake_member<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<bool, AgentTeamError>> {
        let _ = (team_name, member_name);
        Box::pin(async { Ok(false) })
    }
    fn wake_leader<'a>(
        &'a self,
        team_name: &'a str,
        leader_options: AgentOptions,
        wake_prompt: &'a str,
    ) -> BoxFuture<'a, Result<bool, AgentTeamError>>;

    /// 按**团队名**登记 leader 的冻结运行选项；结算后唤醒 leader 时使用。
    ///
    /// 结算发生在后台任务里，拿不到协调器的局部变量，因此选项要存在层上；同一个层服务多支团队，
    /// 所以槽位按团队名索引。协调器在**建队与恢复上下文之后**各提供一次（[`LifecycleLayer`] 的
    /// 实现只是覆盖写入），成员或 leader 的身份变更必须 `dispose` 之后重建实例，不能只改这里。
    ///
    /// 没有登记过选项的团队在结算时**不唤醒** leader，只记一条 WARN：汇报留在邮箱里等 leader
    /// 下一轮排空（见模块文档）。
    ///
    /// # 错误
    ///
    /// 目前只有"槽位登记失败"这一种可能，实现不产生它（登记只是一次进程内映射写入）；保留
    /// `Result` 是为了让协调器能在登记被拒时记 WARN 而**不**把建队/恢复改成失败——建队的事实
    /// 已经落盘，唤醒只是它的后续尽力而为。
    fn set_leader_options(
        &self,
        team_name: &str,
        options: AgentOptions,
    ) -> Result<(), AgentTeamError>;
}

/// 生命周期层的实现：五个上游服务 + 任务运行时端口 + 一份**共享**的轮次台账。
///
/// 句柄可克隆（内部只有一个 `Arc`）：克隆共享同一份台账，因此协调器可以把同一个层同时交给
/// 派生路径与终止路径，而不必让某一方持有唯一所有权。
#[derive(Clone)]
pub struct LifecycleLayer {
    /// 共享状态；克隆只复制这个 `Arc`。
    inner: Arc<LifecycleInner>,
}

impl LifecycleLayer {
    /// 用上游服务、持久化端口与**共享的成员台账**构造生命周期层。
    ///
    /// `ledger` 必须与 [`super::ShutdownCoordinator`] 拿到的是**同一个** `Arc`：终止成员时要取消的
    /// 正是本层派生出来的在途轮次（裁决 83）。台账自己持有代次取消信号（见 [`super::members`]
    /// 的"三层取消信号"），因此本构造不再单独接收它；装配在代次退出时先 `cancel` 该信号再让台
    /// 账 `drain`。台账关闭仍要显式 [`LifecycleLayer::drain_rounds`]。
    ///
    /// leader 的冻结选项不在这里给：它的来路是协调器（[`LifecycleLayer::set_leader_options`]）。
    ///
    /// `task_runtime` 是任务登记簿端口：每一轮受理后按它登记一条任务、结算时按它写终态。注册表
    /// 是必需依赖，装配只注入 [`TaskJobsRuntime`](subagent_contracts::ports::TaskJobsRuntime)，它恒报可用；本层
    /// 仍先看 [`TaskRuntimePort::is_available`] 再决定是否登记，那是端口契约的自述能力，生产实现
    /// 不会说"不可用"。
    #[allow(clippy::too_many_arguments)] // 注入形状由契约裁决固定：八项上游端口。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        archive: Arc<dyn TeamArchive>,
        mailbox: Arc<dyn Mailbox>,
        identity: Arc<dyn IdentityResolver>,
        ledger: Arc<Mutex<MemberLedger>>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        events: TeamEventSink,
        history: Arc<TaskHistoryLayer>,
    ) -> Self {
        Self {
            inner: Arc::new(LifecycleInner {
                runtime,
                session,
                archive,
                mailbox,
                identity,
                ledger,
                task_runtime,
                events,
                history,
                leader_options: Mutex::new(BTreeMap::new()),
                permission_modes: Mutex::new(None),
            }),
        }
    }

    /// 提供计划模式所需的权限服务；只有两项都在场时才启用“先建请求模式、再切到 plan”的流程。
    pub fn set_permission_modes(
        &self,
        query: Option<Arc<SessionPermissionModeQueryService>>,
        switch: Option<Arc<SessionPermissionModeSwitchService>>,
    ) {
        let modes = match (query, switch) {
            (Some(query), Some(switch)) => Some(PermissionModes { query, switch }),
            _ => None,
        };
        *lock(&self.inner.permission_modes) = modes;
    }

    /// 由协调器按**团队名**提供 leader 的冻结 `AgentOptions`（唤醒 leader 的唯一来路）。
    ///
    /// 结算发生在后台任务里，拿不到协调器的局部变量，因此选项存在层上；同一个层服务多支团队，
    /// 所以槽位按团队名索引——无键的槽位会被后一支团队覆盖，结算时就会用错 leader 的选项
    /// （运行时返回 `AgentOptionsConflict`，唤醒静默降级）。覆盖写入：协调器每次变更 leader 的
    /// 选项（例如重建实例之后）都应重新提供一次；成员或 leader 的身份变更必须 `dispose` 之后再
    /// 重建实例，不能只改这里。
    ///
    /// 没有该团队的条目时结算**不唤醒** leader，只记一条 WARN：汇报留在邮箱里等 leader 下一轮
    /// 排空。
    ///
    /// 这是实现本身；[`MemberLifecycle::set_leader_options`] 只是它的端口形态（协调器按 trait
    /// 持有本层，拿不到具体类型）。
    pub fn set_leader_options(&self, team_name: &str, options: AgentOptions) {
        lock(&self.inner.leader_options).insert(team_name.to_owned(), options);
    }

    /// 一个成员当前活跃的轮次数（诊断与测试用）。
    ///
    /// 台账本身有 [`MemberLedger::running_rounds`]；这里只是把"台账在层里"这件事封住，让诊断与
    /// 用例不必拿到台账的所有权就能观察轮次。
    pub async fn running_rounds(&self, team_name: &str, member_name: &str) -> u32 {
        lock(&self.inner.ledger).running_rounds(team_name, member_name)
    }

    /// 取消并 join 所有在途轮次，然后关闭**共享**台账（幂等）。
    ///
    /// # 只给代次退出用
    ///
    /// 这一层与 [`super::ShutdownCoordinator`] 拿到的是**同一份**台账（裁决 83），因此本方法关闭的
    /// 就是整代的那一份：关闭之后这一代的派生一律被拒（`the member ledger is closed`），
    /// 关闭不可逆。**终止单个成员不要走这里**——`ShutdownCoordinator::terminate` 只对该成员调
    /// [`MemberLedger::cancel_member`]，取消它自己的在途轮次，台账保持可继续派生。
    ///
    /// 语义与 [`MemberLedger::drain`] 相同：先取消再 join。被取消的轮次通常不结算，但取消可能
    /// 落在结算已经开始的窗口里（部分结算），见 [`super::members`] 的模块文档。它**不**取消代次
    /// 令牌（那是装配的职责）。
    ///
    /// 台账在 `std::sync::Mutex` 里，因此"关闭 + 取消 + 取走任务"在锁内完成，join 在锁外等待
    /// （`std::sync::MutexGuard` 不能跨 `await`）。join 的等待**没有上限**：在途
    /// `wait_submission` 只有被取消才会返回，所以本方法一定会结束，但代次退出会一直等到各轮次
    /// 真的退出为止。
    ///
    /// 不返回 `Result`：关闭与 join 都是结构上不可能失败的动作（单个监控任务的恐慌已经由
    /// 运行时上报，[`super::members`] 只把它记成 WARN），一个恒为 `Ok` 的返回值只会让调用方
    /// 以为存在可处理失败。
    pub async fn drain_rounds(&self) {
        let tasks = {
            let mut ledger = lock(&self.inner.ledger);
            ledger.close()
        };
        join_rounds(tasks).await;
    }
}

/// 生命周期层的共享状态：上游服务、持久化端口、台账与按团队索引的 leader 选项。
///
/// 单独成型是因为结算 future 必须是 `'static`：它持有这个 `Arc`，因此结算路径可以在台账的后台
/// 任务里跑，而不必借用调用方。
struct LifecycleInner {
    /// 代理运行时服务：受理成员轮次、等终态、查 leader 状态、唤醒 leader。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：建成员会话。
    session: Arc<SessionService>,
    /// 团队档案层：成员在册状态的唯一事实源。
    archive: Arc<dyn TeamArchive>,
    /// 成员消息箱：把 idle 汇报写给 leader，并在唤醒前确认有未读。
    mailbox: Arc<dyn Mailbox>,
    /// 身份层：绑成员归属指针，并由**成员**会话反查团队。
    ///
    /// 唤醒路径**不读它**（裁决 96）：团队名由调用方给、leader 会话由档案给，`codeagent.team`/
    /// `membership` 指针只服务成员身份（成员反查、投递归属与审批绑定）。
    identity: Arc<dyn IdentityResolver>,
    /// 轮次台账：轮次 future 的唯一所有者，与关闭协调器共享同一份。
    ///
    /// 用 `std::sync::Mutex` 而不是异步锁：终止路径要在同步上下文里按成员取消在途轮次，且台账的
    /// 临界区只有"查一次状态""登记一个轮次"这类短动作，不跨 `await`（join 在锁外等）。
    ledger: Arc<Mutex<MemberLedger>>,
    /// 任务登记簿端口：每轮登记一条任务、结算时写终态；不可用时本层不登记任何任务。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 团队事件的唯一发射出口：轮次受理发 `running`、结算发 `idle`，失败只记 WARN。
    events: TeamEventSink,
    /// 按团队名索引的 leader 冻结选项；没有条目的团队结算不唤醒。
    leader_options: Mutex<BTreeMap<String, AgentOptions>>,
    /// 计划模式所需的权限模式查询与切换服务；缺任一项时 `force_plan` 退回直接以 `plan` 建会话。
    permission_modes: Mutex<Option<PermissionModes>>,
    /// 团队任务历史：每轮结算追加一条。
    history: Arc<TaskHistoryLayer>,
}

/// 进入计划模式并记录“进入前模式”所需的两项权限服务。
#[derive(Clone)]
struct PermissionModes {
    /// 查询当前会话模式；首次查询会建立权限插件的会话记录。
    query: Arc<SessionPermissionModeQueryService>,
    /// 切换到目标模式；从已有记录切换到 `plan` 时记录进入前模式。
    switch: Arc<SessionPermissionModeSwitchService>,
}

impl LifecycleInner {
    /// 派生一轮工作；步骤与失败点见模块文档。
    ///
    /// 取 `Arc<Self>` 而不是 `&self`：结算 future 要在台账的后台任务里跑，必须自己持有这份状态。
    async fn spawn_member(
        self: Arc<Self>,
        request: SpawnMember,
    ) -> Result<MemberInfo, AgentTeamError> {
        let SpawnMember {
            team_name,
            member,
            task_prompt,
            caller_session,
            caller_agent,
        } = request;
        // 1. 台账已关闭或代次已取消：不再建会话、不再提交，避免留下无人推进的运行。两者分开回答
        //    （关闭是内部状态错误，取消是取消），调用方据此区分"重试无意义"与"这一代结束了"。
        //    档案层与 fs 层还会各自拒绝已取消令牌的操作，这里只是第一道门。
        {
            let ledger = lock(&self.ledger);
            if ledger.is_closed() {
                return Err(closed_ledger());
            }
            if ledger.is_cancelled() {
                return Err(AgentTeamError::Cancelled);
            }
        }
        // 2. 档案：团队标识与成员在册的唯一事实源。
        let manifest = self.archive.load(&team_name).await?;
        // 任务登记要按 leader 会话认领归属；它在建会话时被移进参数，先留一份。
        let leader_session = caller_session.clone();
        // 3. 成员会话：会话标识 = 成员代理标识，父会话 = leader 会话。成员行的 `cwd` 与
        //    `initial_task` 有意不参与（成员与 leader 共用目录；初始任务走本轮的 prompt.text），
        //    见模块文档。
        let session_id = SessionId::from(member.member_agent_id.as_str());
        // 强制计划：先以“进入计划前的模式”建会话，再切到 plan。权限插件在从已有记录切到 plan 时
        // 会保存 pre_plan_mode，成员批准 ExitPlanMode 后才能恢复到这个模式。直接以 plan 建会话会
        // 让权限插件的 pre_plan_mode 为空，批准后只能退回 default。
        let permission_modes = if member.force_plan {
            lock(&self.permission_modes).clone()
        } else {
            None
        };
        let initial_mode = if permission_modes.is_some() {
            member
                .pre_plan_mode
                .as_deref()
                .or(member.permission_mode.as_deref())
        } else {
            member.permission_mode.as_deref()
        };
        self.session
            .api
            .create_session(CreateSessionParams {
                session_id: Some(session_id.clone()),
                parent_session_id: Some(caller_session),
                agent: Some(TEAMMATE_AGENT.to_owned()),
                permission_mode: permission_mode(initial_mode),
                ..CreateSessionParams::default()
            })
            .await
            .map_err(|error| crate::error::session_error(&member.member_agent_id, error))?;
        if let Some(modes) = permission_modes {
            // 第一次查询建立该会话的权限记录（从创建会话时指定的模式开始），随后这次切换才会把
            // “进入计划前的模式”写进 pre_plan_mode。
            modes
                .query
                .get_session_permission_mode(session_id.as_str().to_owned())
                .await
                .map_err(|_| plan_mode_error())?;
            modes
                .switch
                .switch_session_permission_mode(SessionModeSwitch {
                    session: session_id.as_str().to_owned(),
                    mode: "plan".to_owned(),
                })
                .await
                .map_err(|_| plan_mode_error())?;
        }
        // 4. 归属指针：先有档案、后写指针（见身份层模块文档）。失败时会话已经建好，尽力撤掉指针，
        //    不让"指针在、成员没跑起来"的半成品留在会话上。
        if let Err(error) = self
            .identity
            .bind(
                &session_id,
                MembershipPointer {
                    team_id: manifest.team_id.clone(),
                    team_name: team_name.clone(),
                    member_id: member.member_id.clone(),
                    member_name: member.name.clone(),
                    color: member.color.clone(),
                    role: TeamRole::Member,
                },
            )
            .await
        {
            self.discard_pointer(&team_name, &member, &session_id).await;
            return Err(error);
        }
        // 5. 受理一轮工作：后台轮次不等待终态，这里是"提交"而不是"执行"。
        let receipt = match self
            .runtime
            .api
            .run_agent(RunAgentRequest::new(
                session_id.clone(),
                Prompt::text(task_prompt),
                member_options(&member, &caller_agent, &team_name),
            ))
            .await
        {
            Ok(receipt) => receipt,
            Err(error) => {
                self.discard_pointer(&team_name, &member, &session_id).await;
                return Err(crate::error::agent_error(error));
            }
        };
        // 6. 任务登记：只在这一轮已受理之后登记，端口不可用时完全跳过（保持降级行为）。
        let register_started = Instant::now();
        let task_id = self
            .register_round_task(&team_name, &member, &leader_session)
            .await;
        observe::round_registered(
            &team_name,
            &member.name,
            if task_id.is_some() {
                "registered"
            } else {
                "unavailable"
            },
            u64::try_from(register_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            None,
        );
        // 7. 事件：`run_agent` 已经受理，发 `running`。放在登记台账之前：此刻结算 future 还没
        //    被创建，事件顺序因此必然是 `running` → `idle`（多线程运行时上也不会倒序）。代价是
        //    不对称：若紧随其后的 `ledger.spawn` 失败（代次恰在此刻退出），事件流会留下一条没有
        //    `idle` 的 `running`。这里接受这个不对称——受理是已经成立的事实，台账登记失败只记
        //    WARN、没有可重试的接收方，也不该为了事件顺序把已受理的轮次说成没发生。
        self.events.member_status_changed(
            &team_name,
            &member.name,
            Some(member.member_agent_id.as_str()),
            Some(leader_session.as_str()),
            MemberStatus::Running,
        );
        // 8. 登记台账：这一轮此后由台账拥有。
        let round = MemberRound {
            team_name: team_name.clone(),
            member_name: member.name.clone(),
            session_id,
            submission_id: receipt.submission_id.to_string(),
            task_id: task_id.clone(),
            started_at: Utc::now(),
        };
        let settle = settle_future(&self, &round);
        // 锁不跨 `await`：登记是同步动作，之后函数直接返回。
        let mut ledger = lock(&self.ledger);
        if let Err(error) = ledger.spawn(round, settle) {
            // 建会话与提交都发生在取锁之前：这一次"代次刚好在这一刻退出"的竞态会让已经受理的
            // 运行没有监控任务。`MemberLedger::spawn` 只在台账已关闭时失败，也就是代次/台账正在
            // 退出；这一轮没有结算 future，因此由这里把刚登记的任务收场一次，避免它永远 `Running`。
            // 用 `stop(Shutdown)` 而不是 `finish(Failed)`：取消不是这一轮执行失败，登记簿的记录
            // 应当是被终止；也没有第二个结算方会碰到它。
            drop(ledger);
            stop_registered_task(
                self.task_runtime.as_ref(),
                &team_name,
                &member.name,
                task_id.as_ref(),
                CancelOrigin::Shutdown,
            );
            agent_telemetry::event!(
                Warn,
                "an accepted member round could not be registered in the ledger",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %team_name,
                member_name = %member.name,
                code = error.code(),
                "an accepted member round could not be registered in the ledger"
            );
            return Err(error);
        }
        Ok(MemberInfo {
            member_id: member.member_id,
            name: member.name,
            member_agent_id: member.member_agent_id,
            color: member.color,
            task_id,
        })
    }

    /// 为这一轮登记一条任务，并把编号写回名册里的成员行；端口不可用时返回 `None`。
    ///
    /// **登记上下文**（设计 §7.3 的归属口径，不要改回子会话）：
    ///
    /// - `kind = LocalAgent`：成员轮次就是一次本地代理轮次；
    /// - `description` 是稳定的短句（成员名 + `round`），任务列表直接展示它；
    /// - `root_session_id` / `owner_session_id` 都是 **leader 会话**：登记簿的 `owner` 是父/leader
    ///   会话，`task.*` 的 `sessionID` 与按会话清理都记在它名下；
    /// - `parent_session_id = Some(leader 会话)`：成员会话是 leader 会话的子会话；
    /// - `tool_call = None`：成员派生不是工具调用；
    /// - `attributes` 为空：成员轮次不向 `task.*` 事件透传工具字段（成员名已经在 `description` 里）；
    /// - `counts_as_subagent = false`：团队成员**不计入**会话的并发子代理数。
    ///
    /// 登记成功后把编号写回 [`Member::task_id`]（CAS 循环，见 [`write_member_task`]）：终止路径
    /// 按名册里的编号请求 `stop`，编号不落盘就停不掉任务。
    ///
    /// 端口可用但登记失败时只记 WARN 并返回 `None`（本轮不登记任务，仍由成员台账推进与结算）；
    /// 编号写回名册失败时同样只记 WARN，但**仍然返回**这个编号——任务已登记、本轮结算会用它，
    /// 只是终止路径从名册读不到它。两者都不伪造编号。
    async fn register_round_task(
        &self,
        team_name: &str,
        member: &Member,
        leader_session: &SessionId,
    ) -> Option<TaskId> {
        if !self.task_runtime.is_available() {
            return None;
        }
        let registration = TaskRegistration {
            kind: TaskKind::LocalAgent,
            description: format!("{} round", member.name),
            // 成员一轮一个任务，但同一个成员会跑很多轮：用成员代理标识当编号会在第二轮撞上
            // 在册记录（登记簿按编号去重），因此这里交回登记簿分配，编号写进名册供终止使用。
            task_id: None,
            root_session_id: leader_session.clone(),
            owner_session_id: leader_session.clone(),
            parent_session_id: Some(leader_session.clone()),
            tool_call: None,
            // 成员轮次没有要透传的工具字段：名册里的成员名与 `agent_type` 属于团队侧事实，
            // 任务台账按成员名展示（见 `description`），不借用子代理的 `agent_type` 属性。
            attributes: serde_json::Map::new(),
            counts_as_subagent: false,
            // 成员轮次是后台推进的，不是前台同步交付。
            foreground: false,
        };
        let task_id = match self.task_runtime.register(registration, None) {
            Ok(receipt) => receipt.handle.task_id,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "a member round could not be registered in the task registry",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name,
                    member_name = %member.name,
                    code = crate::error::task_error(error).code(),
                    "a member round could not be registered in the task registry"
                );
                return None;
            }
        };
        if let Err(error) =
            write_member_task(&*self.archive, team_name, &member.name, &task_id).await
        {
            agent_telemetry::event!(
                Warn,
                "the task id of a member round could not be written back to the roster",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name,
                member_name = %member.name,
                code = error.code(),
                "the task id of a member round could not be written back to the roster"
            );
        }
        Some(task_id)
    }

    /// 撤掉一个半成品成员的归属指针；失败只记 WARN。
    ///
    /// 只在第 4/5 步失败时调用：会话已经建好但这一轮没人跑起来。指针留着会让"这个会话是谁"真
    /// 正成立却没有对应的工作，撤销它比留着安全（撤销本身是幂等的）。会话本身不关闭、不删除——
    /// 收场属于成员终止与代次退出路径。
    async fn discard_pointer(&self, team_name: &str, member: &Member, session_id: &SessionId) {
        if let Err(error) = self.identity.unbind(session_id).await {
            agent_telemetry::event!(
                Warn,
                "the membership pointer of a member that never started could not be removed",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name,
                member_name = %member.name,
                code = error.code(),
                "the membership pointer of a member that never started could not be removed"
            );
        }
    }

    /// 一轮的结算：等终态，按终态分流（见模块文档的表格）。
    ///
    /// 结算内的失败不向外抛：这个函数是台账监控任务的执行体，除日志之外没有接收方。档案或邮箱写
    /// 失败只记一条 WARN——那一轮确实结束了，收不收敛都改不了它的终态。
    async fn settle_round(&self, round: &MemberRound) {
        let submission = SubmissionId::from(round.submission_id.clone());
        let report = match self
            .runtime
            .api
            .wait_submission(&round.session_id, &submission)
            .await
        {
            Ok(report) => report,
            Err(error) => {
                self.settle_failed(round, error.code()).await;
                return;
            }
        };
        match report.outcome {
            SubmissionOutcome::Executed(run) => self.settle_executed(round, run).await,
            // 输入没有开始执行：分别给"提交前就被取消"与"运行时没处理"的稳定说明。
            SubmissionOutcome::CancelledBeforeStart => {
                self.settle_failed(round, "the round was cancelled before it started")
                    .await;
            }
            SubmissionOutcome::NotProcessed(reason) => {
                self.settle_failed(round, not_processed_reason(reason))
                    .await;
            }
        }
    }

    /// 已执行报告的结算：完成与被停下的轮次报成功（摘要取回复正文），其余报失败。
    ///
    /// 任务登记簿的结算先于名册：`Completed` / `Stopped` 都结算成 `TaskTerminalStatus::Completed`
    /// （被预算或调用方停下的轮次完成了它的工作，不是执行失败），摘要与用量取运行报告；失败分支
    /// 走 [`LifecycleInner::settle_failed`]。
    async fn settle_executed(&self, round: &MemberRound, run: RunReport) {
        match run.outcome {
            LoopOutcome::Completed => {
                let summary = summary(run.reply.as_deref());
                self.settle_task(
                    round,
                    TaskTerminalStatus::Completed,
                    summary.clone(),
                    Some(run.usage),
                );
                self.record_history(round, TaskHistoryOutcome::Completed)
                    .await;
                let settled = self
                    .finish(
                        &round.team_name,
                        &round.member_name,
                        CompletionStatus::Completed,
                        None,
                        summary,
                    )
                    .await;
                if let Err(error) = settled {
                    log_settle_failure(round, &error);
                }
            }
            LoopOutcome::Stopped => {
                let summary = summary(run.reply.as_deref());
                self.settle_task(
                    round,
                    TaskTerminalStatus::Completed,
                    summary.clone(),
                    Some(run.usage),
                );
                self.record_history(round, TaskHistoryOutcome::Stopped)
                    .await;
                let settled = self
                    .finish(
                        &round.team_name,
                        &round.member_name,
                        CompletionStatus::Stopped,
                        None,
                        summary,
                    )
                    .await;
                if let Err(error) = settled {
                    log_settle_failure(round, &error);
                }
            }
            LoopOutcome::Interrupted | LoopOutcome::Failed => {
                self.settle_failed(round, outcome_reason(run.outcome)).await;
            }
        }
    }

    /// 失败轮次的结算：成员仍回到 `idle`（档案三态里没有失败），汇报带 `failed` 与稳定说明。
    ///
    /// 任务登记簿同样先结算成 `Failed`（摘要与用量都为 `None`：失败轮次没有可交付的结果）。
    async fn settle_failed(&self, round: &MemberRound, reason: &str) {
        self.settle_task(round, TaskTerminalStatus::Failed, None, None);
        self.record_history(round, TaskHistoryOutcome::Failed).await;
        let settled = self
            .finish(
                &round.team_name,
                &round.member_name,
                CompletionStatus::Failed,
                Some(reason.to_owned()),
                None,
            )
            .await;
        if let Err(error) = settled {
            log_settle_failure(round, &error);
        }
    }

    /// 追加一轮任务历史；失败只 WARN，不影响结算。
    async fn record_history(&self, round: &MemberRound, outcome: TaskHistoryOutcome) {
        let record = TaskHistoryRecord {
            team_name: round.team_name.clone(),
            member_name: round.member_name.clone(),
            task_id: round.task_id.as_ref().map(|task| task.as_str().to_owned()),
            submission_id: round.submission_id.clone(),
            started_at: round.started_at,
            finished_at: Utc::now(),
            outcome,
        };
        if self.history.record(&record).await.is_err() {
            agent_telemetry::event!(Warn, "the task history entry could not be appended");
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %round.team_name,
                member_name = %round.member_name,
                "the task history entry could not be appended"
            );
        }
    }

    /// 把这一轮的终态写进任务登记簿；这一轮没有登记任务（端口不可用或登记失败）时什么也不做。
    ///
    /// 返回值刻意丢弃：并发 `stop` 抢先时登记簿给出的是它自己的记录，把返回值当事实会制造第二个
    /// 事实源（与在途 activation 表同一口径）。失败只记 WARN——结算没有接收方，重试只会把同一条终态
    /// 写两次；任务登记簿的收场不再阻塞名册与汇报。
    fn settle_task(
        &self,
        round: &MemberRound,
        status: TaskTerminalStatus,
        summary: Option<String>,
        usage: Option<UsageSummary>,
    ) {
        let Some(task_id) = round.task_id.as_ref() else {
            return;
        };
        let result = TaskTerminalResult {
            status,
            summary,
            usage,
        };
        if let Err(error) = self.task_runtime.finish(
            &TaskHandle {
                task_id: task_id.clone(),
            },
            result,
        ) {
            agent_telemetry::event!(
                Warn,
                "the task of a settled member round could not be finished in the task registry",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %round.team_name,
                member_name = %round.member_name,
                code = crate::error::task_error(error).code(),
                "the task of a settled member round could not be finished in the task registry"
            );
        }
    }

    /// 结算的公共部分：名册置 `idle`（CAS 重试）、写一条 idle 汇报、必要时唤醒 leader。
    ///
    /// 顺序不能换：先名册（带 revision 的 CAS 循环）、再汇报、最后唤醒——唤醒的作用是让 leader 去
    /// 读邮箱，汇报没落盘就唤醒等于叫它白跑一趟。名册写稳之后即使汇报失败，成员也已经是 `idle`
    /// （宁可少一条汇报，也不让"汇报说空闲、名册说运行中"）。
    async fn finish(
        &self,
        team_name: &str,
        member_name: &str,
        completion: CompletionStatus,
        failure_reason: Option<String>,
        last_turn_summary: Option<String>,
    ) -> Result<(), AgentTeamError> {
        let current = self.archive.load(team_name).await?;
        let status = current
            .members
            .iter()
            .find(|member| member.name == member_name)
            .map(|member| member.status)
            .ok_or_else(|| AgentTeamError::MemberNotFound {
                team_name: team_name.to_owned(),
                member_name: member_name.to_owned(),
            })?;
        // 状态机只把 running 结算成 idle；已经 shutdown_requested 的成员保持原状态，
        // 等关闭接受路径收尾，不能被结算静默改回 idle。
        let next = transition(Some(status), MemberTrigger::RoundSettled)
            .next
            .unwrap_or(MemberStatus::Idle);
        let (manifest, member) =
            write_member_status(&*self.archive, team_name, member_name, next, Utc::now()).await?;
        // 名册已经写稳（写后重读确认）——`idle` 事件跟着名册事实走，不跟着汇报的投递走：汇报写
        // 失败时这一轮也结束了、没有重试机会；事件若排在汇报之后，下游会永远停在 `running`。
        // 汇报本身仍尽力写，失败按结算失败记 WARN（见模块文档的取舍）。
        if next != status {
            self.events.member_status_changed(
                team_name,
                member_name,
                Some(member.member_agent_id.as_str()),
                manifest.leader_session.as_ref().map(SessionId::as_str),
                next,
            );
        }
        self.events
            .teammate_idle(
                team_name,
                member_name,
                Some(member.member_agent_id.as_str()),
                manifest.leader_session.as_ref().map(SessionId::as_str),
            )
            .await;
        // 唤醒 prompt 只放一句摘要：消息体走 leader 下一轮的邮箱附件，不重复注入。
        let prompt = wake_prompt(member_name, last_turn_summary.as_deref());
        self.mailbox
            .append(
                team_name,
                LEADER_MAILBOX,
                member_name,
                NewMailboxEntry {
                    sender: member_name.to_owned(),
                    recipient: LEADER_MAILBOX.to_owned(),
                    body: None,
                    structured: Some(StructuredMessage::IdleReport {
                        reason: idle_reason(completion),
                        completion,
                        failure_reason,
                        task_id: member.task_id,
                        last_turn_summary,
                    }),
                    request_id: None,
                    expires_at: None,
                },
            )
            .await?;
        self.wake_settled_leader(&manifest, member_name, &prompt)
            .await;
        Ok(())
    }

    /// 唤醒的判断与执行；失败只记一条 WARN（汇报已经落盘，详见模块文档）。
    ///
    /// 放在结算里 `await` 而不是另起一个任务：唤醒是结算的最后一步，结算 future 跑完才算这一轮
    /// 结束——调用方因此可以"看到轮次归零"就认为"该做的都做过"。
    ///
    /// leader 选项按 `manifest.name`（团队名）查：同一个层服务多支团队，不能共用一个槽位。leader
    /// 会话由 `wake_leader` 从档案读（裁决 96），这里不再先看一遍名册里的 `leader_session`。
    async fn wake_settled_leader(&self, manifest: &TeamManifest, member_name: &str, prompt: &str) {
        let Some(options) = lock(&self.leader_options).get(&manifest.name).cloned() else {
            agent_telemetry::event!(
                Warn,
                "the coordinator has not supplied the leader options of this team; the idle report waits for the leader's next turn",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %manifest.name,
                member_name,
                "the coordinator has not supplied the leader options of this team; the idle report waits for the leader's next turn"
            );
            return;
        };
        // 结算路径没有异步接收方：唤醒失败只记日志（直接调 `wake_leader` 的调用方仍拿到错误）。
        if let Err(error) = self.wake_leader(&manifest.name, options, prompt).await {
            agent_telemetry::event!(
                Warn,
                "the leader could not be woken after a member round settled",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name = %manifest.name,
                member_name,
                code = error.code(),
                "the leader could not be woken after a member round settled"
            );
        }
    }

    /// 唤醒 leader：档案 → 状态 → 未读 → 提交（判定顺序见模块文档）。
    ///
    /// 团队名与 leader 会话都来自**档案**（裁决 96）：调用方给出团队名，`leader_session` 由
    /// `TeamArchive::load` 读出；档案没有记录 leader 会话时没有可唤醒的会话，记一条 WARN 并返回
    /// `false`。**不读归属指针**——那条指针是成员身份的来路，leader 是主会话本身。
    ///
    /// 提交用 `steer: Some(true)`：leader 已经 `Idle`，插队与排队等价，但显式给值让语义不依赖
    /// 缺省；交互式语义属于进程的启动方式，唤醒请求不需要也不携带它。
    async fn wake_leader(
        &self,
        team_name: &str,
        leader_options: AgentOptions,
        wake_prompt: &str,
    ) -> Result<bool, AgentTeamError> {
        let manifest = self.archive.load(team_name).await?;
        let Some(leader_session) = manifest.leader_session else {
            agent_telemetry::event!(
                Warn,
                "the team archive does not record the leader session; the idle report waits for the leader's next turn",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name,
                "the team archive does not record the leader session; the idle report waits for the leader's next turn"
            );
            return Ok(false);
        };
        let snapshot = self
            .runtime
            .api
            .status(&leader_session)
            .map_err(crate::error::agent_error)?;
        if snapshot.agent_state.status != VisibilityStatus::Idle {
            return Ok(false);
        }
        let pending = self
            .mailbox
            .pending(team_name, &leader_session, LEADER_MAILBOX, WAKE_SCAN_LIMIT)
            .await?;
        // 只要这批未读里有任意一条可唤醒就唤醒：更早的协议消息不能压住之后的空闲汇报。
        if !pending.iter().any(wakeable) {
            return Ok(false);
        }
        match self
            .runtime
            .api
            .run_agent(run_request(
                leader_session.clone(),
                Prompt::text(wake_prompt.to_owned()),
                leader_options,
            ))
            .await
        {
            Ok(_) => Ok(true),
            // 排队输入已满：本轮不唤醒，汇报仍在邮箱里等 leader 下次空闲（设计约定的降级）。
            Err(AgentError::QueueFull) => {
                agent_telemetry::event!(
                    Warn,
                    "the leader input queue is full; the wake-up is skipped and the report stays in the mailbox",
                    session_id = &leader_session,
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    session_id = %leader_session,
                    "the leader input queue is full; the wake-up is skipped and the report stays in the mailbox"
                );
                Ok(false)
            }
            // leader 实例的 `AgentOptions` 与这里登记的冻结选项不一致：说明宿主装配该实例时用了
            // 别的形状。这是一次装配口径不一致，不是本轮结算的失败——汇报仍在邮箱里，记一条固定
            // WARN 后按"本轮不唤醒"处理（装配契约见设计 §14.1）。
            Err(AgentError::AgentOptionsConflict) => {
                agent_telemetry::event!(
                    Warn,
                    "the leader instance was assembled with different agent options; the wake-up is skipped and the report stays in the mailbox",
                    session_id = &leader_session,
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    session_id = %leader_session,
                    team_name,
                    "the leader instance was assembled with different agent options; the wake-up is skipped and the report stays in the mailbox"
                );
                Ok(false)
            }
            Err(error) => Err(crate::error::agent_error(error)),
        }
    }

    /// 同进程成员的即时唤醒：确认空闲、运行时空闲、邮箱有未读后提交一轮。
    ///
    /// 不建会话、不绑指针；会话与归属指针在派生时已经存在。分屏/跨进程成员不走这里，由各自
    /// 进程的 watcher 处理（设计 §4.2.11）。
    async fn wake_member(
        self: Arc<Self>,
        team_name: &str,
        member_name: &str,
    ) -> Result<bool, AgentTeamError> {
        let manifest = self.archive.load(team_name).await?;
        let member = manifest
            .members
            .iter()
            .find(|member| member.name == member_name)
            .cloned()
            .ok_or_else(|| AgentTeamError::MemberNotFound {
                team_name: team_name.to_owned(),
                member_name: member_name.to_owned(),
            })?;
        if member.status != MemberStatus::Idle {
            return Ok(false);
        }
        let session_id = SessionId::from(member.member_agent_id.as_str());
        let snapshot = self
            .runtime
            .api
            .status(&session_id)
            .map_err(crate::error::agent_error)?;
        if snapshot.agent_state.status != VisibilityStatus::Idle {
            return Ok(false);
        }
        let pending = self
            .mailbox
            .pending(team_name, &session_id, &member.name, WAKE_SCAN_LIMIT)
            .await?;
        if pending.is_empty() {
            return Ok(false);
        }
        // 状态机只允许 idle + RoundStarted 走向 running。
        if transition(Some(member.status), MemberTrigger::RoundStarted).next
            != Some(MemberStatus::Running)
        {
            return Ok(false);
        }
        let Some(leader_session) = manifest.leader_session.clone() else {
            agent_telemetry::event!(
                Warn,
                "the team archive does not record the leader session; the member wake-up is skipped",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                team_name,
                member_name,
                "the team archive does not record the leader session; the member wake-up is skipped"
            );
            return Ok(false);
        };
        let receipt = match self
            .runtime
            .api
            .run_agent(run_request(
                session_id.clone(),
                Prompt::text(WAKE_MEMBER_PROMPT.to_owned()),
                member_options(&member, &manifest.leader_id, team_name),
            ))
            .await
        {
            Ok(receipt) => receipt,
            Err(AgentError::QueueFull) => {
                agent_telemetry::event!(
                    Warn,
                    "the member input queue is full; the message stays in the mailbox",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name,
                    member_name,
                    "the member input queue is full; the message stays in the mailbox"
                );
                return Ok(false);
            }
            Err(error) => return Err(crate::error::agent_error(error)),
        };
        if let Err(error) = self
            .set_status(team_name, &member.name, MemberStatus::Running)
            .await
        {
            agent_telemetry::event!(
                Warn,
                "the member status could not be set to running after a wake-up",
            );
            tracing::warn!(
                target = crate::LOG_TARGET,
                team_name,
                member_name,
                code = error.code(),
                "the member status could not be set to running after a wake-up"
            );
        }
        let register_started = Instant::now();
        let task_id = self
            .register_round_task(team_name, &member, &leader_session)
            .await;
        observe::round_registered(
            team_name,
            &member.name,
            if task_id.is_some() {
                "registered"
            } else {
                "unavailable"
            },
            u64::try_from(register_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            None,
        );
        self.events.member_status_changed(
            team_name,
            &member.name,
            Some(member.member_agent_id.as_str()),
            Some(leader_session.as_str()),
            MemberStatus::Running,
        );
        let round = MemberRound {
            team_name: team_name.to_owned(),
            member_name: member.name.clone(),
            session_id,
            submission_id: receipt.submission_id.to_string(),
            task_id: task_id.clone(),
            started_at: Utc::now(),
        };
        let settle = settle_future(&self, &round);
        let mut ledger = lock(&self.ledger);
        if let Err(error) = ledger.spawn(round, settle) {
            drop(ledger);
            stop_registered_task(
                self.task_runtime.as_ref(),
                team_name,
                &member.name,
                task_id.as_ref(),
                CancelOrigin::Shutdown,
            );
            return Err(error);
        }
        Ok(true)
    }
    /// 档案状态迁移：按"读 → 改 → 写 → 重读确认"的 CAS 循环改目标成员的状态。
    ///
    /// 与 [`LifecycleLayer::finish`] 共用 [`write_member_status`]：只有它能在版本冲突时把状态写稳，
    /// 否则 Task 23 依赖的 `ShutdownRequested` 会被并发写者静默吞掉。
    async fn set_status(
        &self,
        team_name: &str,
        member_name: &str,
        status: MemberStatus,
    ) -> Result<(), AgentTeamError> {
        write_member_status(&*self.archive, team_name, member_name, status, Utc::now())
            .await
            .map(|_| ())
    }
}

impl MemberLifecycle for LifecycleLayer {
    /// 见 [`MemberLifecycle::spawn`] 与模块文档的步骤说明。
    fn spawn<'a>(
        &'a self,
        request: SpawnMember,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentTeamError>> {
        // 结算 future 需要 `'static`：把共享状态克隆进后台任务，不借用调用方。
        let inner = Arc::clone(&self.inner);
        Box::pin(async move { inner.spawn_member(request).await })
    }

    /// 见 [`MemberLifecycle::mark_idle`]：完成态由本方法负责，其余终态走同一条私有结算路径。
    fn mark_idle<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
        round_summary: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(async move {
            self.inner
                .finish(
                    team_name,
                    member_name,
                    CompletionStatus::Completed,
                    None,
                    summary(round_summary),
                )
                .await
        })
    }

    /// 见 [`MemberLifecycle::mark_status`]：档案 CAS 写入，成员不在册即 `MemberNotFound`。
    fn mark_status<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
        status: MemberStatus,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(self.inner.set_status(team_name, member_name, status))
    }

    /// 见 [`MemberLifecycle::running_rounds`]：读台账里的活跃轮次计数。
    fn running_rounds<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, u32> {
        Box::pin(async move { LifecycleLayer::running_rounds(self, team_name, member_name).await })
    }

    /// 见 [`MemberLifecycle::wake_leader`] 与模块文档的"唤醒 leader"一节。
    /// 见 [MemberLifecycle::wake_member]。
    fn wake_member<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<bool, AgentTeamError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move { inner.wake_member(team_name, member_name).await })
    }
    fn wake_leader<'a>(
        &'a self,
        team_name: &'a str,
        leader_options: AgentOptions,
        wake_prompt: &'a str,
    ) -> BoxFuture<'a, Result<bool, AgentTeamError>> {
        Box::pin(
            self.inner
                .wake_leader(team_name, leader_options, wake_prompt),
        )
    }

    /// 见 [`MemberLifecycle::set_leader_options`]：委托给同名的固有方法（覆盖写入）。
    ///
    /// 登记只是一次进程内映射写入，没有可失败的步骤，因此恒为 `Ok(())`；协调器仍然按
    /// `Result` 处理，以便登记被拒时不把建队/恢复改成失败。
    fn set_leader_options(
        &self,
        team_name: &str,
        options: AgentOptions,
    ) -> Result<(), AgentTeamError> {
        LifecycleLayer::set_leader_options(self, team_name, options);
        Ok(())
    }
}

/// 把一轮的完成情况映射为空闲原因。
///
/// 规格要求空闲原因覆盖「可用 / 被打断 / 失败」：正常完成、被中止、执行失败分别对应
/// `turn_finished`、`interrupted`、`failed`；`blocked` 只用于等待输入或审批。
fn idle_reason(completion: CompletionStatus) -> IdleReason {
    match completion {
        CompletionStatus::Completed => IdleReason::TurnFinished,
        CompletionStatus::Stopped => IdleReason::Interrupted,
        CompletionStatus::Failed => IdleReason::Failed,
    }
}
/// 成员的 `AgentOptions`：同一实例的后续提交必须逐字段一致，因此这里只做一次性翻译。
fn member_options(member: &Member, caller_agent: &AgentId, team_name: &str) -> AgentOptions {
    AgentOptions {
        // 契约与运行时各自定义 `AgentId`：只换类型，不改值（与派发层的做法一致）。
        agent_id: RuntimeAgentId::from(member.member_agent_id.as_str()),
        parent_agent_id: Some(RuntimeAgentId::from(caller_agent.as_str())),
        agent_name: member.name.clone(),
        agent_type: TEAMMATE_AGENT.to_owned(),
        // 团队成员不属于子代理形态，不写派发形态。
        agent_kind: None,
        system_prompt: TEAM_SYSTEM_PROMPT.to_owned(),
        extras: member_extras(member, team_name),
        // 团队成员没有 agent.md 定义：快照只带成员模型，其余展示字段为空。
        source: TEAM_SOURCE.to_owned(),
        presenter: AgentPresenter {
            model: member_model(member.model.as_ref()),
            ..AgentPresenter::default()
        },
    }
}

/// leader 的冻结 `AgentOptions`：协调器在建队与恢复上下文之后按团队登记它。
///
/// 字段口径（与成员的 [`member_options`] 同源，只有身份相关项不同）：
///
/// - `agent_id` 取档案里的 [`TeamManifest::leader_id`]（leader 的**代理标识**，不是会话标识）；
/// - `parent_agent_id = None`：leader 是主会话本身，没有父代理；
/// - `agent_name` 固定 [`LEADER_AGENT_NAME`]、`agent_type` 与 `source` 与成员一致
///   （`teammate` / `team`）——它们参与实例复用比较，同一 leader 的每次唤醒必须逐字段一致；
/// - `extras` 与成员同一组四键，`role` 写 `leader`；`.member` 取**leader 成员行**的标识
///   （没有这样一行时写空串）、`.color` 取它的识别色（没有时写显式 `null`，与身份的交叉校验
///   口径一致）；
/// - `tool_policy` 与 `model` 都是 `None`：leader 的工具策略与模型由宿主首轮装配决定，本插件
///   没有依据收窄或替换它们。
///
/// `leader_member` 由调用方从名册里解析：leader 通常**不在**名册里（它不是成员行），此时两个
/// 身份字段取上面的空值——唤醒只需要一个与首轮一致的实例身份，缺一个成员行不该让唤醒失效。
pub(crate) fn leader_options(
    manifest: &TeamManifest,
    leader_member: Option<&Member>,
) -> AgentOptions {
    let extra_member = leader_member.map_or_else(String::new, |member| member.member_id.clone());
    let extra_color = match leader_member.and_then(|member| member.color.as_ref()) {
        Some(color) => Value::String(color.clone()),
        None => Value::Null,
    };
    AgentOptions {
        agent_id: RuntimeAgentId::from(manifest.leader_id.as_str()),
        parent_agent_id: None,
        agent_name: LEADER_AGENT_NAME.to_owned(),
        agent_type: TEAMMATE_AGENT.to_owned(),
        // 团队成员不属于子代理形态，不写派发形态。
        agent_kind: None,
        system_prompt: TEAM_SYSTEM_PROMPT.to_owned(),
        extras: BTreeMap::from([
            (EXTRA_TEAM.to_owned(), Value::String(manifest.name.clone())),
            (EXTRA_MEMBER.to_owned(), Value::String(extra_member)),
            (EXTRA_COLOR.to_owned(), extra_color),
            (EXTRA_ROLE.to_owned(), Value::String(LEADER_ROLE.to_owned())),
        ]),
        source: TEAM_SOURCE.to_owned(),
        // leader 的配置快照由主会话首轮装配决定；本层没有依据补全。
        presenter: AgentPresenter::default(),
    }
}

/// 四个 `extras` 键的冻结快照；取值口径与身份层 `cross_check` 的比较口径逐项一致。
///
/// 取值直接构造 JSON，不经 `serde_json::to_value`：颜色只有"有/没有"两种，角色在这里恒为成员，
/// 两者都是编译期可知的形状。这样每次派生少一次可能失败的序列化，也不必为它准备 `expect`。
fn member_extras(member: &Member, team_name: &str) -> AgentExtras {
    BTreeMap::from([
        (EXTRA_TEAM.to_owned(), Value::String(team_name.to_owned())),
        // 注意是成员**标识**而不是成员名：`.name` 才是名字，交叉校验按这个口径比较。
        (
            EXTRA_MEMBER.to_owned(),
            Value::String(member.member_id.clone()),
        ),
        // 没有颜色时写显式 `null`（不是缺键）：缺键与"没有颜色"在交叉校验里是两件事。
        (
            EXTRA_COLOR.to_owned(),
            match &member.color {
                Some(color) => Value::String(color.clone()),
                None => Value::Null,
            },
        ),
        (EXTRA_ROLE.to_owned(), Value::String(MEMBER_ROLE.to_owned())),
    ])
}

/// 名册状态写入的尝试次数：版本冲突很少连续出现三次，超过就是有人在持续改同一行。
const ROSTER_ATTEMPTS: usize = 3;

/// 名册状态三次都没被确认时的固定说明。
const ROSTER_CONCURRENT: &str = "the member roster changed concurrently";

/// 把成员状态写成目标值，并在重读确认之后返回落盘的名册与目标成员行。
///
/// 为什么不是"读一次、写一次"：[`TeamArchive::save`](super::archive::TeamArchive::save) 在版本
/// 不一致时按**磁盘优先**合并并照样返回 `Ok`，于是并发写者会静默吞掉本次改动（名册停在
/// `running`，汇报却说成员空闲；或者 `ShutdownRequested` 被别的写者覆盖）。这里的循环是：
///
/// 1. 读当前名册；
/// 2. 改目标成员的状态与 `updated_at`；
/// 3. 用**读到的** revision 写；
/// 4. **重读**并确认目标成员的状态确实是 `status`——`save` 的返回值是"它写下去的那份"，只有
///    重读才回答"现在磁盘上是什么"；
/// 5. 不一致就回到第 1 步，最多 [`ROSTER_ATTEMPTS`] 次；仍是错的报
///    `Internal { detail: "the member roster changed concurrently" }`。
///
/// 成员被别的写者移出名册时直接报 `MemberNotFound`（重试也写不回来）。返回的成员行是确认过的
/// 那一份，调用方据此取 `task_id`，不需要再读一次档案。
pub(crate) async fn write_member_status(
    archive: &dyn TeamArchive,
    team_name: &str,
    member_name: &str,
    status: MemberStatus,
    updated_at: DateTime<Utc>,
) -> Result<(TeamManifest, Member), AgentTeamError> {
    for _ in 0..ROSTER_ATTEMPTS {
        let manifest = archive.load(team_name).await?;
        let Some(position) = manifest
            .members
            .iter()
            .position(|member| member.name == member_name)
        else {
            return Err(member_not_found(team_name, member_name));
        };
        let revision = manifest.revision;
        let mut next = manifest;
        next.members[position].status = status;
        next.members[position].updated_at = updated_at;
        archive.save(next, revision).await?;
        let stored = archive.load(team_name).await?;
        let Some(member) = stored
            .members
            .iter()
            .find(|member| member.name == member_name)
        else {
            return Err(member_not_found(team_name, member_name));
        };
        if member.status == status {
            let member = member.clone();
            return Ok((stored, member));
        }
    }
    Err(AgentTeamError::Internal {
        detail: ROSTER_CONCURRENT.to_owned(),
    })
}

/// 把一轮登记的任务编号写回名册里的成员行，并在重读确认之后返回。
///
/// 与 [`write_member_status`] 同一套 CAS 循环（读 → 改 → 带读到的 revision 写 → 重读确认），
/// 理由也相同：[`TeamArchive::save`](super::archive::TeamArchive::save) 在版本冲突时按磁盘优先
/// 合并并照样返回 `Ok`，并发写者会静默把这次编号写入吞回去。
///
/// 编号必须落盘才能被终止路径看到：[`ShutdownCoordinator`](super::ShutdownCoordinator) 只按名册
/// 里的 [`Member::task_id`] 请求 `stop`。成员不在册时返回 `MemberNotFound`（重试也写不回来）；
/// 三次写入都没能确认时返回 `Internal { detail: "the member roster changed concurrently" }`。
pub(crate) async fn write_member_task(
    archive: &dyn TeamArchive,
    team_name: &str,
    member_name: &str,
    task_id: &TaskId,
) -> Result<(), AgentTeamError> {
    for _ in 0..ROSTER_ATTEMPTS {
        let manifest = archive.load(team_name).await?;
        let Some(position) = manifest
            .members
            .iter()
            .position(|member| member.name == member_name)
        else {
            return Err(member_not_found(team_name, member_name));
        };
        let revision = manifest.revision;
        let mut next = manifest;
        next.members[position].task_id = Some(task_id.clone());
        next.members[position].updated_at = Utc::now();
        archive.save(next, revision).await?;
        let stored = archive.load(team_name).await?;
        let Some(member) = stored
            .members
            .iter()
            .find(|member| member.name == member_name)
        else {
            return Err(member_not_found(team_name, member_name));
        };
        if member.task_id.as_ref() == Some(task_id) {
            return Ok(());
        }
    }
    Err(AgentTeamError::Internal {
        detail: ROSTER_CONCURRENT.to_owned(),
    })
}

/// 把成员从名册里移除，返回移除之后的档案。
///
/// 与 [`write_member_status`] 同一套 CAS 循环（读 → 改 → 带读到的 revision 写 → 重读确认），
/// 理由也相同：[`TeamArchive::save`](super::archive::TeamArchive::save) 在版本冲突时按磁盘优先
/// 合并并照样返回 `Ok`，并发写者会静默把这次移除吞回去。
///
/// **幂等**：成员已经不在册时不再写档案，直接返回当前档案——"不在册"就是"已经移除"，终止路径
/// 因此可以重复收敛而不报 `MemberNotFound`。档案读不出来按档案层的错误返回；三次写入都没能确认
/// 时返回 `Internal { detail: "the member roster changed concurrently" }`。
pub(crate) async fn remove_member(
    archive: &dyn TeamArchive,
    team_name: &str,
    member_name: &str,
) -> Result<TeamManifest, AgentTeamError> {
    for _ in 0..ROSTER_ATTEMPTS {
        let manifest = archive.load(team_name).await?;
        let Some(position) = manifest
            .members
            .iter()
            .position(|member| member.name == member_name)
        else {
            return Ok(manifest);
        };
        let revision = manifest.revision;
        let mut next = manifest;
        next.members.remove(position);
        archive.save(next, revision).await?;
        let stored = archive.load(team_name).await?;
        if stored
            .members
            .iter()
            .all(|member| member.name != member_name)
        {
            return Ok(stored);
        }
    }
    Err(AgentTeamError::Internal {
        detail: ROSTER_CONCURRENT.to_owned(),
    })
}

/// 一个邮箱条目是否值得唤醒 leader：`idle_report` 与有正文的纯文本算普通汇报。
///
/// 其余结构化协议消息（`close_request`、`close_rejection`、`task_assignment`、`rule_update`、
/// `mode_set_request`）各有处理器，不参与唤醒（设计 F-TC-17 的类别条件）。**发送者不过滤**：
/// leader 的邮箱只收团队成员的投递，本期没有跨团队写入方。
fn wakeable(entry: &MailboxEntry) -> bool {
    match &entry.structured {
        Some(StructuredMessage::IdleReport { .. }) => true,
        Some(_) => false,
        None => entry
            .body
            .as_deref()
            .is_some_and(|body| !body.trim().is_empty()),
    }
}

/// 成员不在册的固定错误：`MemberNotFound` 的两个字段直接来自调用参数。
fn member_not_found(team_name: &str, member_name: &str) -> AgentTeamError {
    AgentTeamError::MemberNotFound {
        team_name: team_name.to_owned(),
        member_name: member_name.to_owned(),
    }
}

/// 成员模型的翻译：`Inherit` 与未指定一样交给运行时默认，`Specific` 换成运行期形状。
///
/// 模型域引用与运行期形状在契约边界转换：接入标识原样透传，`reasoning_effort` 保持
/// 成员行声明的取值；`max_tokens` 恒为 `None`——成员行的模型选择里没有这个字段，编造一个
/// 上界会悄悄改变输出预算。
fn member_model(model: Option<&MemberModel>) -> Option<ModelRef> {
    match model {
        None | Some(MemberModel::Inherit) => None,
        Some(MemberModel::Specific {
            provider,
            model,
            reasoning_effort,
        }) => Some(ModelRef {
            provider: provider.clone(),
            model: model.clone(),
            reasoning_effort: reasoning_effort.clone(),
            max_tokens: None,
        }),
    }
}

/// 把一轮回复压成结算摘要：去掉首尾空白，空回复按"没有可总结内容"处理，并按唤醒上限截断。
///
/// 上限取 [`WAKEUP_SUMMARY_MAX_CHARS`]：这条摘要同时进邮箱记录与唤醒 prompt，两者都要小——
/// 邮箱是短队列，prompt 是插队输入。截断保留**尾部**（最近的进展最有用）。
fn summary(text: Option<&str>) -> Option<String> {
    let text = text?.trim();
    if text.is_empty() {
        return None;
    }
    Some(truncate_tail(text, WAKEUP_SUMMARY_MAX_CHARS))
}

/// 唤醒 prompt：固定首句 + 成员名 +（截断后的）摘要。消息体仍走邮箱附件，这里只给一句。
fn wake_prompt(member_name: &str, summary: Option<&str>) -> String {
    match summary {
        Some(text) => format!("{WAKE_PROMPT} {member_name}: {text}"),
        None => format!("{WAKE_PROMPT} {member_name}."),
    }
}

/// 没开始执行的提交的稳定说明：不转发上游 `Debug`（可能带路径），只给一句人能读的原因。
fn not_processed_reason(reason: NotProcessedReason) -> &'static str {
    match reason {
        NotProcessedReason::Failed { .. } => "the previous run of the member failed",
        NotProcessedReason::StartFailed => "the round failed to start",
        NotProcessedReason::Faulted => "the member instance faulted",
        NotProcessedReason::Closing => "the member instance was closing",
    }
}

/// 已执行但没成功收场的原因：`Interrupted`/`Failed` 各自一句固定说明。
fn outcome_reason(outcome: LoopOutcome) -> &'static str {
    match outcome {
        LoopOutcome::Interrupted => "the round was interrupted",
        LoopOutcome::Failed => ROUND_FAILED,
        // 完成与停止在上游分流，这里给同一句兜底，避免出现"没有原因"的失败汇报。
        LoopOutcome::Completed | LoopOutcome::Stopped => ROUND_FAILED,
    }
}

/// 记一条结算失败：结算没有接收方，日志是唯一出口；属性只放稳定错误码与两个名字。
fn log_settle_failure(round: &MemberRound, error: &AgentTeamError) {
    agent_telemetry::event!(
        Warn,
        "a settled member round could not be written back to the team"
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name = %round.team_name,
        member_name = %round.member_name,
        code = error.code(),
        "a settled member round could not be written back to the team"
    );
}

/// 生成一轮的结算 future：持有共享状态与轮次副本，交给台账。
fn settle_future(inner: &Arc<LifecycleInner>, round: &MemberRound) -> SettleFuture {
    let inner = Arc::clone(inner);
    let round = round.clone();
    Box::pin(async move { inner.settle_round(&round).await })
}

/// 台账已关闭时的固定错误（与 [`MemberLedger::spawn`] 的拒绝文案一致）。
fn closed_ledger() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: "the member ledger is closed".to_owned(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/lifecycle/tests.rs"]
mod tests;

/// 组装一次 leader 唤醒的提交：显式插队，交互式语义取自进程的启动上下文。
fn run_request(
    session_id: SessionId,
    prompt: Prompt,
    agent_options: AgentOptions,
) -> RunAgentRequest {
    let mut request = RunAgentRequest::new(session_id, prompt, agent_options);
    request.steer = Some(true);
    request
}

/// 成员会话无法进入计划模式时的固定错误；上游细节不进入调用方载荷。
fn plan_mode_error() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: "the member session could not enter plan mode".to_owned(),
    }
}
