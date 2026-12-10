//! 团队的领域端口。
//!
//! 端口只回答“协同层能对团队做什么”：建队与解散、派生成员、成员消息投递、成员关闭与
//! 终止、成员模式批量切换、团队与成员查询、身份解析与恢复、孤儿回收与存活判定。档案
//! 落盘、邮箱分片、成员监督与审批回流都由实现方决定，不通过端口暴露。
//!
//! 端口是对象安全的：每个方法都返回 [`BoxFuture`]，`Self` 不出现在参数和返回类型里，
//! 因此实现方可以放进 [`crate::AgentCoordinationService`] 的 `Arc<dyn AgentTeam>` 字段，
//! 消费方经 Cordis 服务引用调用。端口自身不保存调用方身份：需要归属校验的方法由调用方
//! 显式传入会话标识或 [`crate::subagent::CallerContext`]。

use core_contracts::SessionId;

use super::r#type::{
    CreateMemberRequest, CreateTeamRequest, Identity, LivenessReport, MemberDetail, MemberInfo,
    MemberOperationResult, ModeChangeResult, SendMessageRequest, SendMessageResult,
    SetMemberModesRequest, TeamInfo, TeamSummary,
};
use crate::AgentCoordinationError;
use crate::subagent::{BoxFuture, CallerContext};

/// 团队端口：团队档案、成员派生、消息投递、成员生命周期与查询。
///
/// 调用方是团队工具（建队、解散、派生、发消息、关闭、终止、改模式）、leader 侧团队
/// 上下文（身份解析、恢复、存活巡检）和 REST 适配层（列表、成员详情）。实现方是
/// agent_coordination 插件。
///
/// 端口不做隐式降级：被特性开关关闭时返回 [`AgentCoordinationError::FeatureDisabled`]，
/// 显式请求分屏后端时返回 [`AgentCoordinationError::UnsupportedRuntime`]，档案与邮箱的
/// 读写失败各自映射为具体变体，由调用方决定提示方式。任务运行时不可用不是错误：成员照常
/// 派生与运行，只是不登记任务、[`MemberInfo::task_id`] 留空。
pub trait AgentTeam: Send + Sync {
    /// 建一支团队，返回写入档案之后的团队视图。
    ///
    /// 职责：校验特性开关与“一个会话至多一支团队”，规整团队名（冲突时生成唯一名）、
    /// 写入档案（`revision` 从 0 起、原子替换）并登记会话清理。
    ///
    /// 调用方：`TeamCreate` 工具。团队名冲突不报错：实现生成唯一名，调用方必须使用返回值
    /// 里的实际团队名。
    ///
    /// 失败约定：特性开关关闭返回 [`AgentCoordinationError::FeatureDisabled`]；该会话已经
    /// 有一支团队返回 [`AgentCoordinationError::TeamExists`]（一个会话至多一支团队，提示
    /// 先解散既有团队；团队名冲突不是这个变体）；档案读写失败返回
    /// [`AgentCoordinationError::Archive`] 或 [`AgentCoordinationError::ArchiveCorrupt`]，
    /// 读取失败时保留原件、不覆盖写；会话登记失败返回 [`AgentCoordinationError::Meta`]。
    ///
    /// 状态影响：成功时成员表为空、该会话成为 leader 会话；失败不留下档案，也不登记清理。
    fn create_team<'a>(
        &'a self,
        request: CreateTeamRequest,
    ) -> BoxFuture<'a, Result<TeamInfo, AgentCoordinationError>>;

    /// 解散一支团队：确认成员收场后删除团队目录与档案。
    ///
    /// 职责：先与仍活跃的成员协商收场，全部收场后删除团队目录并撤销会话清理登记；
    /// 删除不可恢复，成员会话与转录保留。
    ///
    /// 调用方：`TeamDelete` 工具；会话退出时的宿主清理也走同一入口，`session_id` 是被清理
    /// 的会话。
    ///
    /// 失败约定：团队不存在返回 [`AgentCoordinationError::TeamNotFound`]；`session_id` 不是
    /// 该团队的 leader 会话返回 [`AgentCoordinationError::Internal`]，`detail` 固定为
    /// `only the team leader may disband the team`（裁决 93：这里**不用** `NotOwner`——该变体的
    /// `agent_id` 字段只能点名一个子代理标识，而解散的归属主体是 leader **会话**，"不是本团队
    /// leader"这句话在 `NotOwner` 里表达不出来，硬塞会给出误导性的标识）；等待收场后仍有活跃成员
    /// 返回 [`AgentCoordinationError::MembersStillActive`]（`active_members` 列出未收场的
    /// 成员名，调用方据此提示逐个关闭或终止，而不是重试解散）；档案或目录操作失败返回
    /// [`AgentCoordinationError::Archive`]。
    ///
    /// 状态影响：成功返回后该团队从列表与磁盘上消失；失败时档案与成员保持调用前的状态。
    fn disband_team<'a>(
        &'a self,
        team_name: &'a str,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>>;

    /// 派生一个团队成员，返回定位该成员所需的最小视图。
    ///
    /// 职责：规整成员名、分配成员标识与识别色、按需登记任务、创建成员会话、写归属指针、
    /// 追加档案并启动成员的第一轮工作。成员的执行形态本期恒为进程内，普通子代理的派发
    /// 门控与工具装配同样适用。
    ///
    /// 调用方：`Agent` 工具的团队参数分支（与普通派发共用同一个工具执行绑定）。
    ///
    /// 失败约定：特性开关关闭返回 [`AgentCoordinationError::FeatureDisabled`]；团队不存在
    /// 返回 [`AgentCoordinationError::TeamNotFound`]；同名成员在册返回
    /// [`AgentCoordinationError::MemberExists`]；成员名、模型或权限模式不被接受返回
    /// [`AgentCoordinationError::MissingField`]、[`AgentCoordinationError::InvalidMode`] 或
    /// [`AgentCoordinationError::ModelAliasUnresolved`]；`caller` 不是该团队 leader 返回
    /// [`AgentCoordinationError::NotOwner`]；档案写入失败返回
    /// [`AgentCoordinationError::Archive`]。
    ///
    /// 状态影响：成功返回后成员才在册，`status` 为 `Running`、`task_id` 有值（任务运行时
    /// 不可用时为 `None`）；失败不留下成员、会话与任务记录，也不占用并发额度。
    fn create_member<'a>(
        &'a self,
        request: CreateMemberRequest,
    ) -> BoxFuture<'a, Result<MemberInfo, AgentCoordinationError>>;

    /// 给团队里的一个成员投递一条消息。
    ///
    /// 职责：校验收件人在册，把消息追加到该 (发送者, 收件人) 分片并推进存储序号，返回写入
    /// 确认。投递只保证落盘，不保证收件人已经读过或已经动手。
    ///
    /// 归属：只有**本团队**的 leader 或成员可以投递（`caller` 是团队的 `leader_session`，或
    /// 由它反查得到的团队身份就是本团队）。别的会话即使知道团队名也不能往这支团队的邮箱里写
    /// 消息——leader 会把成员投递当作用户消息读。
    ///
    /// 调用方：`SendMessage` 工具。
    ///
    /// 失败约定：团队不存在返回 [`AgentCoordinationError::TeamNotFound`]；调用方不是本团队
    /// 的 leader 或成员返回 [`AgentCoordinationError::Internal`]（固定说明
    /// `only team members may message this team`）；收件人不在册返回
    /// [`AgentCoordinationError::MemberNotFound`]，此时不写邮箱；写入未确认送达返回
    /// [`AgentCoordinationError::MailboxWriteFailed`]（消息不落盘，由调用方决定是否重发）；
    /// 读取邮箱状态失败返回 [`AgentCoordinationError::MailboxRead`]。
    ///
    /// 状态影响：只写邮箱，不改变任何成员状态；`recipient_name` 是规整之后的实际收件人名。
    fn send_message<'a>(
        &'a self,
        request: SendMessageRequest,
    ) -> BoxFuture<'a, Result<SendMessageResult, AgentCoordinationError>>;

    /// 请求一个成员协商关闭。
    ///
    /// 职责：投递带请求标识与有效期的关闭请求，等成员当前轮自然收场后停止它的任务并更新
    /// 档案状态。成员自己决定是否接受；拒绝时必须给出原因，原因经邮箱回传，leader 才能
    /// 知道为何没关闭。
    ///
    /// 调用方：`team.member.shutdown` REST 与团队工具。调用方身份显式给出（[`CallerContext`]），
    /// 不是被操作成员自己声明的。
    ///
    /// 归属：只有**本团队的 leader 会话**可以请求关闭：判断口径是档案的 `leader_session`，
    /// 不是请求里的团队名。别的会话即使知道团队名也不能改变这支团队的名册——与
    /// [`AgentTeam::disband_team`] 的归属口径一致。
    ///
    /// 失败约定：团队或成员不存在返回 [`AgentCoordinationError::TeamNotFound`] /
    /// [`AgentCoordinationError::MemberNotFound`]；调用方不是本团队 leader 返回
    /// [`AgentCoordinationError::Internal`]（固定说明
    /// `only the team leader may perform this operation`，不点名任何成员）；成员已终止时返回
    /// [`AgentCoordinationError::MemberNotFound`]（它已不在册）；任务结算失败返回
    /// [`AgentCoordinationError::Task`]；档案写入失败返回 [`AgentCoordinationError::Archive`]。
    ///
    /// 状态影响：请求送达后成员为 `ShutdownRequested`，仍可被唤醒；成员拒绝后回到
    /// `Running`，拒绝原因不在本次返回值里。
    fn shutdown_member<'a>(
        &'a self,
        caller: &'a CallerContext,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>>;

    /// 强制终止一个成员：中断当前轮次、结算排队输入并置终态。
    ///
    /// 职责：不走协商，直接中断正在执行的工作、结算排队输入、停止已登记的任务并收敛名册。
    /// 终止不可恢复，需要继续协作只能重新派生成员。
    ///
    /// 调用方：`team.member.terminate` REST、解散团队与孤儿回收的级联终止。后两者走关闭协调器
    /// 的内部入口（它们本来就没有调用方会话），本方法只服务有调用方身份的外部入口。
    ///
    /// 归属：与 [`AgentTeam::shutdown_member`] 相同，只有**本团队的 leader 会话**可以终止成员。
    ///
    /// 失败约定：团队或成员不存在返回 [`AgentCoordinationError::TeamNotFound`] /
    /// [`AgentCoordinationError::MemberNotFound`]；调用方不是本团队 leader 返回
    /// [`AgentCoordinationError::Internal`]（固定说明
    /// `only the team leader may perform this operation`）；运行时中断失败返回
    /// [`AgentCoordinationError::Runtime`]；任务结算失败返回 [`AgentCoordinationError::Task`]
    /// 且不影响成员已经收场的事实；档案写入失败返回 [`AgentCoordinationError::Archive`]。
    ///
    /// 状态影响：成功返回终态 `Terminated`，成员从后续名册与存活巡检中消失。
    fn terminate_member<'a>(
        &'a self,
        caller: &'a CallerContext,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberOperationResult, AgentCoordinationError>>;

    /// 列出团队摘要：按会话收窄，或给出全部团队。
    ///
    /// 职责：`session` 是 `Some` 时按会话找团队，`None` 时聚合档案里的**每一支**团队；
    /// 每一项给出成员计数。本期一个会话至多一支团队，因此 `Some` 的结果最多一项。
    /// 计数不含 leader。
    ///
    /// 调用方：`team.list` REST 与 leader 侧团队上下文。REST 的 `session_id` 查询参数可选：
    /// 省略时启动器身份拿全集、设备身份被拒（403），因此端口必须能表达"没有会话"这个作用域。
    /// 只读操作，不改变任何状态。
    ///
    /// 失败约定：档案读取失败返回 [`AgentCoordinationError::Archive`]，档案损坏返回
    /// [`AgentCoordinationError::ArchiveCorrupt`]；该会话没有团队、或档案里一支团队都没有时
    /// 返回空列表，不返回错误。
    fn list_teams<'a>(
        &'a self,
        session: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<TeamSummary>, AgentCoordinationError>>;

    /// 批量切换成员权限模式。
    ///
    /// 职责：一次性把多个成员切到指定模式。批量是全有或全无：任一同名成员不存在就整批失败，
    /// 不做部分生效；已经是目标模式的不计入 `updated_count`。
    ///
    /// 调用方：`team.set_member_modes` REST 与团队工具。调用方身份显式给出
    /// （[`CallerContext`]），不是请求里声明的。
    ///
    /// 归属：只有**本团队的 leader 会话**可以改成员档位（判断口径是档案的 `leader_session`）。
    /// 权限模式是授权决定，成员之间互相提权会绕过 leader，因此这里不接受成员调用。
    ///
    /// 失败约定：团队不存在返回 [`AgentCoordinationError::TeamNotFound`]；调用方不是本团队
    /// leader 返回 [`AgentCoordinationError::Internal`]（固定说明
    /// `only the team leader may perform this operation`）；任一成员不存在返回
    /// [`AgentCoordinationError::MemberNotFound`]（整批失败）；模式名不被接受返回
    /// [`AgentCoordinationError::InvalidMode`]；档案写入失败返回
    /// [`AgentCoordinationError::Archive`]。
    ///
    /// 状态影响：成功时成员档案的 `permission_mode` 更新并递增 `revision`；失败时无任何成员
    /// 被切换。
    fn set_member_modes<'a>(
        &'a self,
        caller: &'a CallerContext,
        request: SetMemberModesRequest,
    ) -> BoxFuture<'a, Result<ModeChangeResult, AgentCoordinationError>>;

    /// 查询单个成员的详情。
    ///
    /// 职责：返回档案快照、当前观测状态与**当前在途**的运行轮次数（尚未结算的轮次，不是历史
    /// 累计的已完成轮数）。只读操作，不改变成员状态。
    ///
    /// 调用方：`get_member` 的 REST/工具适配与团队静态段（名册渲染）。
    ///
    /// 失败约定：团队或成员不存在返回 [`AgentCoordinationError::TeamNotFound`] /
    /// [`AgentCoordinationError::MemberNotFound`]；档案损坏返回
    /// [`AgentCoordinationError::ArchiveCorrupt`]；运行时状态读取失败返回
    /// [`AgentCoordinationError::Runtime`]。
    fn get_member_detail<'a>(
        &'a self,
        team_name: &'a str,
        member_name: &'a str,
    ) -> BoxFuture<'a, Result<MemberDetail, AgentCoordinationError>>;

    /// 按会话反查团队身份。
    ///
    /// 职责：先读 session-meta 的归属指针，缺失时按档案的 leader 会话判断 leader 身份，
    /// 给出团队、成员名、识别色与角色。只读操作，不写任何指针。
    ///
    /// 调用方：审批桥接（填充审批身份）、团队静态段、工具归属校验。
    ///
    /// 失败约定：元数据或档案读取失败返回 [`AgentCoordinationError::Meta`] /
    /// [`AgentCoordinationError::Archive`] / [`AgentCoordinationError::ArchiveCorrupt`]；
    /// 会话不属于任何团队时返回 `Ok(None)`，不返回错误。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>>;

    /// 恢复一个会话的团队上下文。
    ///
    /// 职责：进程重启或会话恢复后按会话找到团队档案并返回团队视图，供实现重新挂成员监督与
    /// 静态段。只读操作，不做写入，也不重建成员会话。
    ///
    /// 调用方：插件装配与会话恢复链路。
    ///
    /// 失败约定：元数据或档案读取失败返回 [`AgentCoordinationError::Meta`] /
    /// [`AgentCoordinationError::Archive`] / [`AgentCoordinationError::ArchiveCorrupt`]；
    /// 会话没有团队时返回 `Ok(None)`，不返回错误。
    fn restore_team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamInfo>, AgentCoordinationError>>;

    /// 回收孤儿团队，返回被回收的团队名。
    ///
    /// 职责：扫描团队目录，只有同时满足四条——档案可解析、不属于当前会话、没有活跃成员、
    /// 超过保留期——才删除；宁可持续残留，也不误删仍在使用的团队。单个团队失败只记录诊断，
    /// 继续处理其余团队。
    ///
    /// 调用方：插件启动时的宿主清理。
    ///
    /// 失败约定：只有整体性读取失败（例如团队根目录不可读）才返回
    /// [`AgentCoordinationError::Archive`]；没有可回收团队时返回空列表。
    ///
    /// 状态影响：成功返回后列出的团队已从磁盘删除；被保留的团队（含档案损坏的）内容不变。
    fn cleanup_orphan_teams<'a>(
        &'a self,
        current_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentCoordinationError>>;

    /// 对一支团队的每个成员做一次存活观测。
    ///
    /// 职责：按运行时信号与内存阶段记录推导每个成员当前所处阶段、是否存活以及超过失联
    /// 阈值的时长。只读操作：不写心跳文件，也不因为判定失联就终止成员；判死动作由调用方或
    /// 成员监督层另行发起。
    ///
    /// 调用方：leader 侧的周期巡检（设计约定 15s 一次）与工具查询。
    ///
    /// 失败约定：团队不存在返回 [`AgentCoordinationError::TeamNotFound`]；档案损坏返回
    /// [`AgentCoordinationError::ArchiveCorrupt`]；运行时状态读取失败返回
    /// [`AgentCoordinationError::Runtime`]。没有成员时返回空列表。
    fn check_heartbeat<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentCoordinationError>>;
}
