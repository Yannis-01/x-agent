//! 团队附件的注册与注销编排：一个静态段（名册）+ 两个动态 Mapper（邮箱、存活状态）。
//!
//! # 三个附件面
//!
//! 附件服务有两个注入面，团队各用其中一半（设计 §7.5）：
//!
//! | 附件 | 注入面 | 时机 | 进转录 |
//! |---|---|---|---|
//! | `team_context` | 静态段（`team_context`） | 每次请求求值 | 否 |
//! | `teammate_mailbox` | `context/attachments` 瀑布（`mailbox`） | `TurnStart` | 是 |
//! | `teammate_heartbeat_status` | `context/attachments` 瀑布（`heartbeat`） | `ContextAssembly` | 是 |
//!
//! 三个面的附件内容都是渲染好的文本（各模块的 `render_text`）：写进会话的只有这一份，界面上
//! 显示为文本片段，发给模型的消息由各类型登记的序列化服务从它得到。静态段按
//! `AttachmentContext.session_id` 同步查缓存，每次请求求值、不落转录；两个动态 Mapper 的产物
//! 会写进会话转录。附件只有经过序列化服务才会进入模型请求，所以三个类型都必须登记（见
//! [`register`]）。
//!
//! # 注册、幂等与注销
//!
//! [`register`] 分两步：登记三个序列化服务，再登记名册静态段。
//!
//! 契约没有注销序列化服务的接口，因此同一 `ContextAttachmentsService` 上第二次登记同一类型会
//! 拿到"已注册"。第二代的 `apply` 正会撞上它（静态段可以被注销、序列化器不能），所以重复登记
//! **按幂等处理**：记一条 DEBUG 后继续，不因此让静态段登记失败。静态段名已被占用是另一回事
//! （同一代内重复注册），仍然返回 [`AgentTeamError::Internal`]。
//!
//! [`unregister`] 只移除静态段；序列化服务留在附件服务里，缓存由持有者清空（见
//! [`unregister`] 的收尾义务）。
//!
//! # 动态 Mapper
//!
//! [`register_mappers`] 把两个全局 Mapper 挂到本次代次的 `context/attachments` waterfall 上：
//!
//! - 邮箱（`mailbox`）：`TurnStart` 时按会话反查团队身份，读该收件人的未读消息；有内容才追加
//!   一个 [`TeammateMailboxAttachment`]；
//! - 存活状态（`heartbeat`）：`ContextAssembly` 时按会话反查团队，调
//!   [`AgentTeam::check_heartbeat`]；
//!   团队不存在（或会话没有团队身份）时静默跳过。
//!
//! 两个 Mapper 都是"累加式"的：只往 `payload.attachments` 追加，不改写别人的附件。邮箱 Mapper
//! 在追加之后推进游标（"注入即已读"，见 `mailbox` 的模块文档），存活状态 Mapper 不写任何状态。
//! 收集失败只记 WARN，不把整轮请求判成失败——附件是尽力而为的输入。
//!
//! 服务缺席（附件服务是可选依赖）时整块跳过：静态段、Mapper 与序列化器都不登记，由装配记一条
//! WARN。

use std::io;
use std::sync::Arc;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{AgentTeam, Identity};
use context_management_contracts::context::context_attachments::{
    AttachmentContext, AttachmentSectionHandle, AttachmentSerializeService,
    StaticAttachmentProvider, attachment_subtype,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::SessionId;
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role};
use subagent_contracts::BoxFuture;

use crate::team::mailbox::Mailbox;

mod heartbeat;
mod mailbox;
mod team_context;

pub use heartbeat::TeammateHeartbeatAttachment;
pub use mailbox::TeammateMailboxAttachment;
pub use team_context::{
    CoordinatorTeamContext, SECTION_NAME, TeamContextAttachment, TeamContextCache,
    TeamContextSource, member_line,
};

/// 静态段注册失败时的固定说明（空名或重名）。
const SECTION_UNAVAILABLE: &str = "the team attachment section could not be registered";

/// 按会话反查团队身份的窄端口。
///
/// 两个动态 Mapper 只需要 [`AgentTeam::resolve_identity`] 一个动作；收窄成它，测试替身就不必
/// 实现整条团队端口（13 个方法）。生产实现是 [`TeamIdentity`]。
pub(crate) trait IdentitySource: Send + Sync {
    /// 由会话反查团队身份；没有团队时返回 `Ok(None)`。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentTeamError>>;
}

/// [`IdentitySource`] 的生产实现：转发给团队端口。
///
/// leader 与成员的两条来路由 [`AgentTeam::resolve_identity`] 统一回答：成员读归属指针，leader
/// 按档案的 `leader_session` 反查（leader 是主会话本身，不写指针，见裁决 96）。
struct TeamIdentity {
    /// 团队端口；与协调器是同一个实例。
    team: Arc<dyn AgentTeam>,
}

impl IdentitySource for TeamIdentity {
    /// 见 [`AgentTeam::resolve_identity`]。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentTeamError>> {
        self.team.resolve_identity(session_id)
    }
}

/// 两个动态 Mapper 需要的进程侧依赖。
///
/// 两份都是端口（按 `Arc<dyn ..>` 持有）：Mapper 只调 [`AgentTeam::resolve_identity`] /
/// [`AgentTeam::check_heartbeat`] 与 [`Mailbox::pending`]，不碰档案与存储的实现。
pub struct MapperServices {
    /// 邮箱层：读收件人的未读消息。
    pub mailbox: Arc<dyn Mailbox>,
    /// 团队端口：身份反查（`resolve_identity`）与存活巡检（`check_heartbeat`）。
    pub team: Arc<dyn AgentTeam>,
}

/// 登记三个序列化服务与名册静态段；返回注销静态段用的句柄。
///
/// 序列化服务按**幂等**登记：同一类型已经登记过（第二代 `apply` 的常态）时只记一条 DEBUG 并继续。
/// 静态段名已被占用（同一代内重复注册）仍然返回 [`AgentTeamError::Internal`]。
///
/// # 错误
///
/// - 静态段名已被占用：`Internal`（固定说明，不含上游自由文本）。
pub fn register(
    attachments: &ContextAttachmentsService,
    teams: Arc<dyn TeamContextSource>,
) -> Result<AttachmentSectionHandle, AgentTeamError> {
    register_serializer(
        attachments,
        attachment_subtype::TEAM_CONTEXT,
        team_context::serializer(),
    );
    register_serializer(
        attachments,
        attachment_subtype::TEAMMATE_MAILBOX,
        mailbox::serializer(),
    );
    register_serializer(
        attachments,
        attachment_subtype::TEAMMATE_HEARTBEAT_STATUS,
        heartbeat::serializer(),
    );
    let provider: Arc<StaticAttachmentProvider> =
        Arc::new(
            move |context: &AttachmentContext| match teams.snapshot(&context.session_id) {
                Some(payload) => Ok(vec![AttachmentMessage::text(
                    attachment_subtype::TEAM_CONTEXT,
                    team_context::render_text(&payload),
                )]),
                None => Ok(Vec::new()),
            },
        );
    attachments
        .api
        .register_static_section(SECTION_NAME, provider)
        .map_err(|_| AgentTeamError::Internal {
            detail: SECTION_UNAVAILABLE.to_owned(),
        })
}

/// 注销静态段；句柄已失效或本就不存在时静默返回。
///
/// 契约把"句柄不存在"定义为 `Ok`，因此这里不返回错误：代次退出时重复注销不该变成一次失败。
///
/// # 代次退出的收尾义务
///
/// 注销**只**移除静态段，不回收另外两样东西，调用方必须自己收尾：
///
/// 1. **序列化服务留在附件服务里**：契约没有注销序列化服务的接口。因此下一代 `apply` 不能换一个
///    干净的附件服务重来时才指望它们消失——[`register`] 会把"已注册"当幂等处理。
/// 2. **缓存要清空**：静态段注销后不会再有请求求值本段，但 [`TeamContextCache`] 仍持有名册快照，
///    持有它的组件（协调器的 source）在代次退出时必须把它丢掉或 [`TeamContextCache::clear_all`]，
///    否则下一个代次读到的是上一代的成员名册。
pub fn unregister(attachments: &ContextAttachmentsService, handle: AttachmentSectionHandle) {
    let _ = attachments.api.unregister_static_section(handle);
}

/// 把邮箱与存活状态两个 Mapper 挂到本次代次的 `context/attachments` waterfall 上。
///
/// 两个 Mapper 都是全局监听器（`ListenerOptions::global()`）：waterfall 由附件服务按请求分发，
/// 监听器需要看到所有会话的收集事件，再由各自的处理器按会话身份决定注不注。
///
/// # 错误
///
/// 监听器登记失败返回 [`io::Error`]：那是代次生命周期层面的故障（例如上下文已经关闭），
/// 由装配决定是降级还是失败。
pub fn register_mappers(
    context: &PluginRunContext,
    services: MapperServices,
) -> Result<(), io::Error> {
    let identity: Arc<dyn IdentitySource> = Arc::new(TeamIdentity {
        team: Arc::clone(&services.team),
    });
    mailbox::register(context, Arc::clone(&identity), services.mailbox)?;
    heartbeat::register(context, identity, services.team)
}

/// 登记一个序列化服务："已注册"按幂等处理。
///
/// 契约只在这个类型已登记时返回 `SessionError::InvalidInput`（序列化器不能注销，第二代的
/// `apply` 必然撞上它）：保留第一次登记的实例，记一条 DEBUG 后继续。DEBUG 里不写"for this
/// generation"——序列化器跨代次存活，重复的恰恰是**下一代的静态段**在向**上一代留下的**
/// 序列化器登记。
///
/// 契约没有定义其它失败；上游若真的给出别的错误，记 WARN（不转发原文）后继续：一次序列化器
/// 登记失败不该连带名册静态段也缺席。
fn register_serializer(
    attachments: &ContextAttachmentsService,
    subtype: &'static str,
    serializer: Box<dyn AttachmentSerializeService>,
) {
    match attachments
        .api
        .register_attachment_serialize_service(subtype, serializer)
    {
        Ok(()) => {}
        Err(SessionError::InvalidInput(_)) => {
            agent_telemetry::event!(
                Debug,
                "the attachment serializer is already registered; the first registration is kept",
            );
            tracing::debug!(
                target: crate::LOG_TARGET,
                attachment_subtype = subtype,
                "the attachment serializer is already registered; the first registration is kept"
            )
        }
        Err(_) => {
            agent_telemetry::event!(Warn, "the attachment serializer could not be registered");
            tracing::warn!(
                target: crate::LOG_TARGET,
                attachment_subtype = subtype,
                "the attachment serializer could not be registered"
            )
        }
    }
}

/// 三个序列化服务共用的实现：附件的文本内容作为一条用户侧文本消息发给模型。
///
/// 内容不是字符串或为空时不产生消息：空附件不会往请求里塞一条空消息。
pub(crate) fn text_serializer() -> Box<dyn AttachmentSerializeService> {
    Box::new(TextSerializer)
}

/// 见 [`text_serializer`]。
struct TextSerializer;

impl AttachmentSerializeService for TextSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let text = attachment.content.as_str().filter(|text| !text.is_empty());
        text.map(|text| AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
        .ok_or_else(|| {
            SessionError::InvalidInput(format!(
                "attachment subtype {:?} has no text content",
                attachment.subtype
            ))
        })
    }
}
