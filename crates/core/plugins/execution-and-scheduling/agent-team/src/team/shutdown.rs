//! 关闭协商与强制终止：三处收敛（名册、身份指针、任务终态）。
//!
//! # 三条路径
//!
//! - **协商退出**（[`ShutdownCoordinator::request_shutdown`]）：先按生命周期层的 CAS 循环把名册
//!   置为 [`MemberStatus::ShutdownRequested`]，再给成员投递一条
//!   [`StructuredMessage::CloseRequest`]。名册先落盘，因为它是"关闭请求已经登记"的事实：反过来
//!   先投递，名册写失败时成员手上会有一条没有任何状态依据的请求，而调用方重试会再投递一条。
//!   投递失败时名册停在 `ShutdownRequested` 而成员**没有收到通知**，调用方应改用
//!   [`ShutdownCoordinator::terminate`] 强制收场（重复 `request_shutdown` 只会幂等返回）。
//!   成员的答复由 `handle_close_rejection`（拒绝）与结算路径（接受）处理。
//! - **关闭被拒**（[`ShutdownCoordinator::handle_close_rejection`]）：成员拒绝时把名册 CAS 回
//!   [`MemberStatus::Running`]，并把拒绝原因写进 leader 的邮箱；重复调用幂等。
//! - **强制终止**（[`ShutdownCoordinator::terminate`]）：按固定顺序
//!   `取消该成员在途轮次 → abort 活动 Run → dispose 实例 → 三处收敛`。顺序是契约的一部分：
//!   先让轮次停止推进，再中断运行，最后释放实例；收敛必须在运行收场之后做，否则名册会被仍在
//!   结算的轮次写回。
//!
//! # 三处收敛
//!
//! [`ShutdownCoordinator::converge`] 把成员从这个世界的三处痕迹里收掉，逐项独立、顺序固定：
//!
//! 1. **名册**：从团队档案的成员表里移除（CAS 循环，写后重读确认，见
//!    [`super::lifecycle`] 的 `remove_member`）。成员本来就不在册时算成功——"不在册"就是"已经
//!    移除"。
//! 2. **身份指针**：删掉成员会话上的 membership 指针。会话标识就是成员档案里的
//!    `member_agent_id`；成员行不可得（档案读不出来或成员已不在册）时没有会话标识可用，这一步
//!    记为失败。
//! 3. **任务终态**：端口**没有**快照读取方法，任务编号也只在登记时由任务运行时分配，因此本层
//!    无法真的查询"任务是否已经终态"。这里把这一步实现为"不再需要停止"：成员没有 `task_id`
//!    时报告成功；有 `task_id` 且端口可用时请求一次 [`TaskRuntimePort::stop`]（来源
//!    [`CancelOrigin::Parent`]），成功即报告成功；端口不可用或请求失败则报告失败。这个限制是
//!    有意的：任务运行时的快照查询落地之后，这一步应改成先读状态、只在非终态时请求终止。
//!
//! 每一步只影响自己的布尔值：名册写失败不妨碍删指针，指针失败不妨碍任务收敛，反之亦然。调用方
//! 拿到的 [`ConvergenceReport`] 因此是三条独立结论，而不是一个全有或全无的成败。
//!
//! # 幂等与重试
//!
//! - `request_shutdown` 幂等：成员已经不是 `Running` 时直接返回它当前的状态，**不**再投递第二条
//!   关闭请求。
//! - `terminate` 幂等：成员已经不在册（终止的观察形态就是"名册里没有它"）时直接返回
//!   [`MemberOperationStatus::Terminated`]，不调用任何运行时方法。档案里没有"已终止"状态，因此
//!   重复终止的可观察结论只能是"它不在册"。
//! - 被中止的终止**可以重试**：`abort`/`dispose` 失败时错误照实上抛，成员仍留在名册上，调用方
//!   重试同一个 `terminate` 是安全的（运行时调用与收敛都幂等）。
//!
//! # 失败与日志
//!
//! 收敛的失败原因只进日志（固定句子 + 稳定错误码），不上抛：收敛是尽力而为的收场，把三项里
//! 某一项的失败变成整个终止的失败，会让调用方失去"另外两项已经收敛"这个事实。`terminate` 的
//! 返回值因此由**名册**这一项决定：名册收敛成功才是 `Terminated`，否则读回成员当前的名册状态
//! （成员已被别的写者移除时仍是 `Terminated`）。
//!
//! # 代次
//!
//! 构造时传入的取消信号用于拒绝**已经退出代次**上的新操作（`Cancelled`）：代次退出之后，运行时
//! 与档案层都在收场，再发起一次关闭协商只会制造无人处理的请求。收敛不检查它——代次退出的收尾
//! 也要能把成员收敛掉。

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{
    Member, MemberOperationResult, MemberOperationStatus, MemberStatus, StructuredMessage,
    TeamManifest,
};
use chrono::Utc;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::service::SessionWorktreeService;
use context_management_contracts::session::session::{SessionCloseReason, SessionError};
use context_management_contracts::session::session_worktree::{WorktreeError, WorktreeExitAction};
use core_contracts::{CancellationToken, SessionId};
use subagent_contracts::BoxFuture;
use subagent_contracts::ports::{CancelOrigin, TaskError, TaskRuntimePort};
use uuid::Uuid;

use super::archive::TeamArchive;
use super::events::{NORMAL_EXIT_REASON, TERMINATED_REASON, TeamEventSink};
use super::identity::IdentityResolver;
use super::lifecycle::{remove_member, write_member_status};
use super::lock;
use super::mailbox::{Mailbox, NewMailboxEntry};
use super::members::MemberLedger;
use super::state::{MemberTrigger, transition};

/// 邮箱里 leader 的收件人名：关闭请求的发送者名与 leader 的邮箱目录都用它。
const LEADER_MAILBOX: &str = "leader";
/// 成员拒绝关闭时写回 leader 的固定前缀：正文 = 前缀 + 成员给出的原因。
const CLOSE_REJECTED_PREFIX: &str = "The member rejected the close request: ";

/// 三处收敛的结果：成功即 `true`，失败只留在布尔值里（原因进日志，不上抛）。
///
/// 三个字段彼此独立：一项失败不改变另外两项的结论。调用方据此区分"完全收场"与"还留了一处
/// 痕迹"，不需要解析错误文案。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ConvergenceReport {
    /// 名册是否已经不再包含该成员。
    pub roster: bool,
    /// 成员会话上的身份指针是否已经删除。
    pub pointer: bool,
    /// 任务是否已经不需要再终止（见模块文档的第三步与它的已知限制）。
    pub task: bool,
}

/// 关闭协商与强制终止的协调器。
///
/// 句柄可克隆（内部只有 `Arc` 与令牌）：装配可以把同一个协调器交给关闭工具、终止工具与代次
/// 收尾路径，而不必让某一方持有唯一所有权。所有方法都按团队名与成员名定位，调用方身份校验与
/// 权限判断在协调器之外（工具层）。
#[derive(Clone)]
pub struct ShutdownCoordinator {
    /// 代理运行时服务：终止链路的中断与实例释放都经它。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：终止链路在移除名册前关闭成员会话。
    session: Arc<SessionService>,
    /// 会话 worktree 服务（可选）：终止前移除成员的工作副本；缺席时跳过。
    worktree: Arc<Mutex<Option<Arc<SessionWorktreeService>>>>,
    /// 团队档案层：成员在册状态的唯一事实源，也是三处收敛的第一处。
    archive: Arc<dyn TeamArchive>,
    /// 成员消息箱：关闭请求投递到成员的邮箱分片。
    mailbox: Arc<dyn Mailbox>,
    /// 身份层：删除成员会话上的 membership 指针。
    identity: Arc<dyn IdentityResolver>,
    /// 成员轮次台账：终止前先取消该成员自己的在途轮次。
    ledger: Arc<Mutex<MemberLedger>>,
    /// 任务运行时端口：终止链路请求任务终态；端口不可用时降级为"不请求"。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 代次取消信号：已退出代次上的新操作按 `Cancelled` 拒绝。
    signal: CancellationToken,
    /// 团队事件的唯一发射出口：关闭请求与终止各发一条，失败只记 WARN。
    events: TeamEventSink,
}

impl ShutdownCoordinator {
    /// 用上游服务、持久化端口、成员台账与代次取消信号构造协调器。
    ///
    /// `ledger` 必须与生命周期层派生成员时用的是**同一份**台账：终止要取消的正是那些轮次。
    /// 各端口按 `Arc<dyn ..>` 注入，测试因此可以逐层换成替身。
    #[allow(clippy::too_many_arguments)] // 注入形状由契约裁决固定：九项上游端口。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        archive: Arc<dyn TeamArchive>,
        mailbox: Arc<dyn Mailbox>,
        identity: Arc<dyn IdentityResolver>,
        ledger: Arc<Mutex<MemberLedger>>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        signal: CancellationToken,
        events: TeamEventSink,
    ) -> Self {
        Self {
            runtime,
            session,
            worktree: Arc::new(Mutex::new(None)),
            archive,
            mailbox,
            identity,
            ledger,
            task_runtime,
            signal,
            events,
        }
    }

    /// 提供成员工作副本服务；缺席时终止链路只关闭会话。
    pub fn set_worktree(&self, worktree: Option<Arc<SessionWorktreeService>>) {
        *lock(&self.worktree) = worktree;
    }

    /// 关闭成员会话并移除工作副本；失败只记 WARN，不阻断名册收敛。
    async fn release_member_resources(
        &self,
        team_name: &str,
        member_name: &str,
        session_id: &SessionId,
    ) {
        let worktree = lock(&self.worktree).clone();
        if let Some(worktree) = worktree {
            match worktree
                .api
                .exit_worktree(session_id, WorktreeExitAction::Remove, false)
                .await
            {
                Ok(_) | Err(WorktreeError::NoActiveWorktree) => {}
                Err(_) => {
                    agent_telemetry::event!(Warn, "the member worktree could not be removed");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        team_name,
                        member_name,
                        "the member worktree could not be removed"
                    )
                }
            }
        }
        match self
            .session
            .api
            .close_session(session_id, Some(SessionCloseReason::UserRequest))
            .await
        {
            Ok(_) | Err(SessionError::NotFound) => {}
            Err(_) => {
                agent_telemetry::event!(Warn, "the member session could not be closed");
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    team_name,
                    member_name,
                    "the member session could not be closed"
                )
            }
        }
    }

    /// 协商退出：按 CAS 循环把名册置 `ShutdownRequested`，再写一条 `close_request`（幂等）。
    ///
    /// 步骤与顺序（见模块文档）：读档案 → 找成员 → 成员不是 `Running` 时直接返回当前状态且**不**
    /// 投递消息 → 按 CAS 循环把名册写成 [`MemberStatus::ShutdownRequested`] → 往
    /// `(recipient = 成员, sender = leader)` 追加一条 [`StructuredMessage::CloseRequest`] → 返回
    /// `ShutdownRequested`。
    ///
    /// 先名册、后投递：名册是"请求已经登记"的事实，投递是通知。反过来先投递的话，名册写失败会
    /// 让成员收到一条没有任何状态依据的关闭请求（名册仍是 `Running`），调用方重试还会再投递
    /// 一条。代价是投递失败时成员没有收到通知：此时名册已经是 `ShutdownRequested` 并返回
    /// [`AgentTeamError::MailboxWriteFailed`]，调用方应改用
    /// [`ShutdownCoordinator::terminate`] 强制收场；再调一次 `request_shutdown` 只会幂等返回
    /// `ShutdownRequested`，不会再投递。
    ///
    /// # 错误
    ///
    /// 团队档案不存在返回 [`AgentTeamError::TeamNotFound`]；成员不在册返回
    /// [`AgentTeamError::MemberNotFound`]；名册写不稳返回档案层/并发写错误（此时**没有**
    /// 消息投递）；投递失败返回 [`AgentTeamError::MailboxWriteFailed`]（名册保持
    /// `ShutdownRequested`）；代次已退出返回 [`AgentTeamError::Cancelled`]。
    pub fn request_shutdown<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move {
            self.refuse_cancelled()?;
            let manifest = self.archive.load(team_name).await?;
            let member = find_member(&manifest, team_name, member_name)?;
            let change = transition(Some(member.status), MemberTrigger::CloseRequested);
            if change.next != Some(MemberStatus::ShutdownRequested) || !change.changed {
                // 幂等：已在关闭中或状态不允许关闭时，不再写第二条请求。
                return Ok(operation_result(
                    team_name,
                    member_name,
                    operation_status(member.status),
                ));
            }
            // 1. 名册先落盘：它是"请求已经登记"的事实，也是重试时的幂等依据。
            //
            //    事件要用的两个取值先留一份：名册写入之后成员行可能已被并发写者改掉，而事件描述的
            //    是"这次请求针对谁、发生在哪支团队的会话下"。
            let member_agent_id = member.member_agent_id.clone();
            let leader_session = manifest.leader_session.clone();
            write_member_status(
                &*self.archive,
                team_name,
                member_name,
                MemberStatus::ShutdownRequested,
                Utc::now(),
            )
            .await?;
            // 名册已经是 `shutdown_requested`（写后重读确认）之后才发事件：状态事实先成立。
            self.events.member_status_changed(
                team_name,
                member_name,
                Some(member_agent_id.as_str()),
                leader_session.as_ref().map(SessionId::as_str),
                MemberStatus::ShutdownRequested,
            );
            // 2. 再投递：名册已是 ShutdownRequested，投递失败时成员只是没被通知，调用方应改走
            //    `terminate`，重复本方法不会再投递。
            let request_id = Uuid::new_v4().to_string();
            self.mailbox
                .append(
                    team_name,
                    member_name,
                    LEADER_MAILBOX,
                    NewMailboxEntry {
                        sender: LEADER_MAILBOX.to_owned(),
                        recipient: member_name.to_owned(),
                        body: None,
                        structured: Some(StructuredMessage::CloseRequest {
                            request_id: request_id.clone(),
                            expires_at: None,
                        }),
                        // 消息级请求标识与结构化消息里的标识取同一个值：答复按它匹配。
                        request_id: Some(request_id),
                        expires_at: None,
                    },
                )
                .await?;
            Ok(operation_result(
                team_name,
                member_name,
                MemberOperationStatus::ShutdownRequested,
            ))
        })
    }

    /// 系统接受关闭：空闲且没有在途轮次时收尾为 `normal_exit`；仍有在途轮次时保持
    /// `shutdown_requested`，等结算后再调用一次。
    ///
    /// 接受是系统处理，不由模型决定；模型只能通过 [`ShutdownCoordinator::handle_close_rejection`]
    /// 拒绝。名册不在 `shutdown_requested` 时幂等返回当前状态，不重复收尾。
    pub fn handle_close_accept<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move {
            self.refuse_cancelled()?;
            let manifest = self.archive.load(team_name).await?;
            let member = find_member(&manifest, team_name, member_name)?;
            if member.status != MemberStatus::ShutdownRequested {
                return Ok(operation_result(
                    team_name,
                    member_name,
                    operation_status(member.status),
                ));
            }
            let running = {
                let ledger = lock(&self.ledger);
                ledger.running_rounds(team_name, member_name)
            };
            if running > 0 {
                // 不中断在途工具调用：保持 shutdown_requested，结算路径完成后再接受。
                return Ok(operation_result(
                    team_name,
                    member_name,
                    MemberOperationStatus::ShutdownRequested,
                ));
            }
            // 状态机只允许 shutdown_requested + CloseAccepted 走向"移出名册"。
            if transition(Some(member.status), MemberTrigger::CloseAccepted)
                .next
                .is_some()
            {
                return Err(AgentTeamError::Internal {
                    detail: "the member could not leave the roster on close acceptance".to_owned(),
                });
            }
            self.terminate_with_reason(team_name, member_name, NORMAL_EXIT_REASON)
                .await
        })
    }
    /// 成员拒绝关闭：名册 CAS 回 `Running`，并把拒绝原因写回 leader 邮箱。
    ///
    /// 前置校验：`reason` 不能为空（全空白也算空）——没有原因的拒绝无法让 leader 判断下一步，
    /// 按 [`AgentTeamError::MissingField`]（`field = "reason"`）拒绝，不改任何状态。
    ///
    /// 动作顺序：读档案 → 找成员 → **只有**名册处于 [`MemberStatus::ShutdownRequested`] 时才动作
    /// → 按 CAS 循环把名册写回 [`MemberStatus::Running`] → 往
    /// `(recipient = leader, sender = 成员)` 追加一条**纯文本**消息（固定前缀 + 原因，
    /// `request_id` 原样保留）→ 返回 `Running`。
    ///
    /// 幂等：成员不是 `ShutdownRequested` 时直接返回它当前的状态且**不**写邮箱——重复投递一条拒绝
    /// 会让 leader 以为成员反复拒绝。先名册后邮箱的理由与
    /// [`ShutdownCoordinator::request_shutdown`] 相同：名册回到 `Running` 是"成员确实还能被唤醒"
    /// 的事实；投递失败时返回 [`AgentTeamError::MailboxWriteFailed`]，名册仍停在
    /// `Running`（拒绝已被接受，只是 leader 没收到通知，它下一轮能从名册看到状态）。
    ///
    /// leader 邮箱的排空与游标推进属于协调器的收信路径（后续任务），本层只提供这次写回。
    ///
    /// # 错误
    ///
    /// 原因为空返回 [`AgentTeamError::MissingField`]；团队档案不存在返回
    /// [`AgentTeamError::TeamNotFound`]；成员不在册返回
    /// [`AgentTeamError::MemberNotFound`]；名册写不稳返回档案层/并发写错误；邮箱写入失败
    /// 返回 [`AgentTeamError::MailboxWriteFailed`]；代次已退出返回
    /// [`AgentTeamError::Cancelled`]。
    pub fn handle_close_rejection<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
        request_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move {
            if reason.trim().is_empty() {
                return Err(AgentTeamError::MissingField {
                    field: "reason".to_owned(),
                });
            }
            self.refuse_cancelled()?;
            let manifest = self.archive.load(team_name).await?;
            let member = find_member(&manifest, team_name, member_name)?;
            if member.status != MemberStatus::ShutdownRequested {
                // 幂等：不是"已请求关闭"的成员没有可拒绝的请求，也不再写第二条拒绝。
                return Ok(operation_result(
                    team_name,
                    member_name,
                    operation_status(member.status),
                ));
            }
            // 1. 名册先回到 `Running`：成员确实还能被唤醒，这是事实。
            write_member_status(
                &*self.archive,
                team_name,
                member_name,
                MemberStatus::Running,
                Utc::now(),
            )
            .await?;
            // 2. 再把拒绝通知 leader：纯文本、固定前缀 + 成员给出的原因、保留请求标识。
            self.mailbox
                .append(
                    team_name,
                    LEADER_MAILBOX,
                    member_name,
                    NewMailboxEntry {
                        sender: member_name.to_owned(),
                        recipient: LEADER_MAILBOX.to_owned(),
                        body: Some(format!("{CLOSE_REJECTED_PREFIX}{reason}")),
                        structured: None,
                        request_id: Some(request_id.to_owned()),
                        expires_at: None,
                    },
                )
                .await?;
            Ok(operation_result(
                team_name,
                member_name,
                MemberOperationStatus::Running,
            ))
        })
    }

    /// 强制终止：取消轮次 → abort → dispose → 三处收敛。
    ///
    /// 顺序固定（见模块文档）：先取消该成员在途轮次的令牌（让它们不再推进结算），再 `abort` 活动
    /// Run，再 `dispose` 实例，最后 [`ShutdownCoordinator::converge`]——收敛的第三步就是"请求任务
    /// 终止"，因此这里不再单独调用一次 `stop`（重复请求会把同一个任务记成两次终止）。
    ///
    /// 成员已经不在册（包括已经终止过的成员）时直接返回
    /// [`MemberOperationStatus::Terminated`]，**不**调用任何运行时方法：档案里没有"已终止"状态，
    /// 终止的可观察形态就是"它不在册"。这一步先于代次检查：代次已经退出的收尾路径重复终止一个
    /// 已经离册的成员，仍然应当拿到幂等的 `Terminated` 而不是 `Cancelled`。
    ///
    /// 退出原因固定为 [`TERMINATED_REASON`]：显式终止与团队解散的级联终止在事件流里必须可区分，
    /// 解散路径走 [`ShutdownCoordinator::terminate_with_reason`]。
    ///
    /// # 错误
    ///
    /// 团队档案读不出来按档案层错误返回；代次已退出返回
    /// [`AgentTeamError::Cancelled`]（只对仍在册的成员）；`abort` 或 `dispose` 失败按运行时
    /// 的统一映射返回（[`AgentTeamError::Runtime`]），此时成员**仍在名册上**，调用方可以
    /// 重试同一个 `terminate`——取消、`abort`、`dispose` 与收敛都是幂等的。名册收敛失败**不**让
    /// 本方法失败：返回值改为成员当前的名册状态（见模块文档）。
    pub fn terminate<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        self.terminate_with_reason(team_name, member_name, TERMINATED_REASON)
    }

    /// [`ShutdownCoordinator::terminate`] 的实现：`reason` 决定 `team.member.terminated` 的退出原因。
    ///
    /// 解散团队时传 [`DISBANDED_REASON`]，显式强制终止传 [`TERMINATED_REASON`]；除事件载荷外两者
    /// 的行为完全相同（同一套取消、中断、释放与收敛）。
    pub fn terminate_with_reason<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentTeamError>> {
        Box::pin(async move {
            let manifest = self.archive.load(team_name).await?;
            let Some(member) = manifest
                .members
                .iter()
                .find(|member| member.name == member_name)
                .cloned()
            else {
                // 幂等：不在册就是已经终止，零运行时调用，也不被代次拒绝。
                return Ok(operation_result(
                    team_name,
                    member_name,
                    MemberOperationStatus::Terminated,
                ));
            };
            self.refuse_cancelled()?;
            // 1. 取消该成员的在途轮次：先让它们不再推进，再收场会话。
            {
                let ledger = lock(&self.ledger);
                ledger.cancel_member(team_name, member_name);
            }
            let session_id = SessionId::from(member.member_agent_id.as_str());
            // 2. 中断活动 Run；3. 释放实例。失败照实上抛：成员还在名册上，重试是安全的。
            self.runtime
                .api
                .abort(&session_id)
                .await
                .map_err(crate::error::agent_error)?;
            self.runtime
                .api
                .dispose(&session_id)
                .await
                .map_err(crate::error::agent_error)?;
            // 3.5 资源收尾：先移除工作副本，再关闭成员会话；失败只 WARN，名册按三处收敛处理。
            self.release_member_resources(team_name, member_name, &session_id)
                .await;
            // 4. 三处收敛（第三处会请求任务终止）。
            let report = self.converge(team_name, member_name).await;
            if report.roster {
                // 名册收敛成功之后才发终止事件：幂等重试与"没收敛"的路径都不重复发。
                self.events.member_terminated(
                    team_name,
                    member_name,
                    manifest.leader_session.as_ref().map(SessionId::as_str),
                    reason,
                );
                return Ok(operation_result(
                    team_name,
                    member_name,
                    MemberOperationStatus::Terminated,
                ));
            }
            // 名册没收敛：返回读回的名册状态，让调用方知道成员还在（而不是谎报已终止）。
            let stored = self.archive.load(team_name).await?;
            let status = stored
                .members
                .iter()
                .find(|member| member.name == member_name)
                .map_or(MemberOperationStatus::Terminated, |member| {
                    operation_status(member.status)
                });
            Ok(operation_result(team_name, member_name, status))
        })
    }

    /// 三处收敛（名册移除、身份指针、任务终态），逐项独立、顺序固定。
    ///
    /// 三项互不阻塞：名册写失败仍会尝试删指针与请求任务终止；指针删除失败不影响名册与任务；
    /// 任务端口不可用不影响前两项。失败原因只进日志，结果只通过 [`ConvergenceReport`] 的布尔值
    /// 表达。
    ///
    /// 成员一开始就不在册时：名册一项算成功（幂等），指针一项因为没有会话标识而记为失败，任务
    /// 一项算成功（没有可请求终止的任务）。档案读不出来时三项都记为失败——没有事实可以据以收敛。
    ///
    /// 本方法**不**检查代次信号：代次退出的收尾同样要把成员收敛掉。
    pub fn converge<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, ConvergenceReport> {
        Box::pin(async move {
            let manifest = match self.archive.load(team_name).await {
                Ok(manifest) => Some(manifest),
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "the team archive could not be read before converging a member",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        team_name,
                        member_name,
                        code = error.code(),
                        "the team archive could not be read before converging a member"
                    );
                    None
                }
            };
            let member = manifest.as_ref().and_then(|manifest| {
                manifest
                    .members
                    .iter()
                    .find(|member| member.name == member_name)
                    .cloned()
            });
            // 1. 名册：CAS 循环移除，写后重读确认。
            let roster = match remove_member(&*self.archive, team_name, member_name).await {
                Ok(_) => true,
                Err(error) => {
                    warn_step(team_name, member_name, "roster", &error);
                    false
                }
            };
            // 2. 身份指针：会话标识就是成员档案里的 `member_agent_id`。
            let pointer = match &member {
                Some(member) => {
                    let session_id = SessionId::from(member.member_agent_id.as_str());
                    match self.identity.unbind(&session_id).await {
                        Ok(()) => true,
                        Err(error) => {
                            warn_step(team_name, member_name, "pointer", &error);
                            false
                        }
                    }
                }
                None => false,
            };
            // 3. 任务终态：端口只回“终止请求被受理”（不提供状态查询），因此这一步就是
            //    "请求终止并报告是否成功"。
            let task = match (&manifest, &member) {
                // 档案读不出来：没有事实可以判断任务是否还需要停止。
                (None, _) => false,
                // 成员已经不在册：没有可请求终止的任务（幂等）。
                (Some(_), None) => true,
                (Some(_), Some(member)) => match &member.task_id {
                    None => true,
                    Some(task_id) => {
                        if !self.task_runtime.is_available() {
                            // 端口缺席：既不能确认终态，也不能请求终止——如实报告这一项没有收敛。
                            false
                        } else {
                            match self.task_runtime.stop(task_id, CancelOrigin::Parent) {
                                Ok(_) => true,
                                Err(error) => {
                                    warn_task(team_name, member_name, &error);
                                    false
                                }
                            }
                        }
                    }
                },
            };
            ConvergenceReport {
                roster,
                pointer,
                task,
            }
        })
    }

    /// 代次已退出时拒绝新操作：这一代正在收场，再发起关闭协商没有接收方。
    fn refuse_cancelled(&self) -> Result<(), AgentTeamError> {
        if self.signal.is_cancelled() {
            return Err(AgentTeamError::Cancelled);
        }
        Ok(())
    }
}

/// 在名册里找成员；团队存在但成员不在册时报 [`AgentTeamError::MemberNotFound`]。
fn find_member<'a>(
    manifest: &'a TeamManifest,
    team_name: &str,
    member_name: &str,
) -> Result<&'a Member, AgentTeamError> {
    manifest
        .members
        .iter()
        .find(|member| member.name == member_name)
        .ok_or_else(|| AgentTeamError::MemberNotFound {
            team_name: team_name.to_owned(),
            member_name: member_name.to_owned(),
        })
}

/// 档案状态（三态）到操作状态（四态）的翻译：档案里没有 `Terminated`，它只能由"不在册"表达。
fn operation_status(status: MemberStatus) -> MemberOperationStatus {
    match status {
        MemberStatus::Running => MemberOperationStatus::Running,
        MemberStatus::Idle => MemberOperationStatus::Idle,
        MemberStatus::ShutdownRequested => MemberOperationStatus::ShutdownRequested,
    }
}

/// 拼一份成员操作结果：团队名与成员名原样回填。
fn operation_result(
    team_name: &str,
    member_name: &str,
    status: MemberOperationStatus,
) -> MemberOperationResult {
    MemberOperationResult {
        team_name: team_name.to_owned(),
        member_name: member_name.to_owned(),
        status,
    }
}

/// 记一条收敛步骤失败：失败原因只进日志（固定句子 + 稳定错误码），不上抛。
fn warn_step(team_name: &str, member_name: &str, step: &'static str, error: &AgentTeamError) {
    agent_telemetry::event!(Warn, "a convergence step failed");
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name,
        member_name,
        step,
        code = error.code(),
        "a convergence step failed"
    );
}

/// 记一条任务终止请求失败：与 [`warn_step`] 同一口径，只带稳定错误码。
fn warn_task(team_name: &str, member_name: &str, error: &TaskError) {
    let mapped = crate::error::task_error(error.clone());
    agent_telemetry::event!(
        Warn,
        "the member task could not be stopped while converging"
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name,
        member_name,
        step = "task",
        code = mapped.code(),
        "the member task could not be stopped while converging"
    );
}

#[cfg(test)]
#[path = "../../tests/unit/team/shutdown/tests.rs"]
mod tests;
