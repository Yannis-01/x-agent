//! 团队上下文的静态附件段：leader 每轮请求都能看到一份成员名册。
//!
//! # 为什么是"缓存 + 同步快照"
//!
//! 静态段（[`register_static_section`](context_management_contracts::context::context_attachments::ContextAttachmentsApi::register_static_section)）
//! 的求值函数是**同步**闭包（[`StaticAttachmentProvider`]），而团队视图要读档案与运行时状态，
//! 只能异步得到。因此本模块把两者拆开：
//!
//! 1. [`TeamContextCache`] 保存"某个会话当前的名册快照"（进程内、`RwLock<HashMap<..>>`）；
//! 2. 静态段闭包只做一次同步查表：命中就产出一个 [`AttachmentType::TeamContext`] 附件，未命中
//!    （普通会话、成员会话、或还没缓存过）就**不产出附件**——空段不会往请求里塞一条空消息；
//! 3. 调用方（团队协调器）在名册变化后用 [`TeamContextCache::refresh`] 重新求值并刷新缓存。
//!
//! 缓存由 [`TeamContextSource`] 的实现持有并对外提供同步快照（[`TeamContextSource::snapshot`]）：
//! 这样静态段不需要知道缓存放在哪里，也能保持"同步读快照"这条规则。生产装配用的是
//! [`CoordinatorTeamContext`]：它自己读档案与运行时完成求值，并把结果写进与协调器**共享**的同一份
//! [`TeamContextCache`]。
//!
//! # 只给 leader 注入
//!
//! 附件按 `AttachmentContext.session_id` 查缓存，缓存里只有 leader 会话的条目：成员的团队身份由
//! 邮箱排空与审批链路注入，不在静态段里重复。静态段名固定为 [`SECTION_NAME`]，同一服务只允许
//! 注册一次。
//!
//! # 序列化
//!
//! 收集结果写进转录时，附件服务按 [`AttachmentType`] 分发到已注册的序列化服务。本模块注册
//! `TeamContextSerializer`，把 [`TeamContextAttachment`] 渲染成**一条文本消息**（固定表头 +
//! 团队名 + 每行成员），不写附件块、不带任何路径：
//!
//! - 附件服务对未注册类型的字符串负载有兜底序列化，但兜底会包成附件块，而模型接入层只转发
//!   文本、工具调用与两种系统内容；遇到附件块会在发出请求前报参数校验错误，对话就停在那里。
//! - 契约没有"注销序列化服务"的接口，因此序列化服务按**代次**登记一次：同一服务上第二次
//!   [`register`] 返回 [`AgentCoordinationError::Internal`]，不静默覆盖；静态段则可用
//!   [`unregister`] 在代次退出时注销。

use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::BoxFuture;
use agent_coordination_contracts::team::MemberStatus;
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentContext, AttachmentSectionHandle, AttachmentSerializeService,
    AttachmentType, StaticAttachmentProvider,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole, SessionError,
};
use core_contracts::SessionId;

use super::archive::TeamArchive;
use super::observed_status;

/// 静态附件段的名称；附件服务按名称去重，因此同一运行时内是唯一的。
pub const SECTION_NAME: &str = "team_context";

/// 附件文本的固定表头：说明这段内容是团队名册，不写会话标识与路径。
///
/// 这是**模型可见**的文本，与工具载荷、拒绝文案同语言（英文）；模块内的中文叙述只写给维护者。
const HEADER: &str = "Team context (the member roster the leader sees every turn):\n";
/// 团队名那一行的固定前缀：与表头同语言，名字本身由档案给出。
const TEAM_LABEL: &str = "team: ";
/// 第二次注册时的固定说明：契约没有注销序列化服务的接口，重复注册只能拒绝。
const ALREADY_REGISTERED: &str =
    "the team context attachment service is already registered for this generation";
/// 静态段注册失败时的固定说明（空名或重名）。
const SECTION_UNAVAILABLE: &str = "the team context attachment section could not be registered";
/// 负载类型不符时的固定说明：说明哪里不符预期，不转发上游内容。
const WRONG_PAYLOAD: &str = "the attachment payload is not a team context";

/// 团队上下文附件的载荷（写进转录时序列化为纯文本）。
///
/// 载荷只带"渲染所需的一切"：团队名，以及已经排好序、逐行渲染好的成员行（`- 名字 (颜色, 状态)`）。
/// 它不携带路径、会话标识或消息正文——静态段的内容会直接进入模型上下文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeamContextAttachment {
    /// 团队名，序列化后写在表头下方。
    pub team_name: String,
    /// 逐行成员，形如 `- explorer (#8b5cf6, idle)`；行序由产出方决定（通常按名册顺序）。
    pub member_lines: Vec<String>,
}

/// 静态段求值时需要的团队视图（只读）。
///
/// 两个方法分工固定：[`TeamContextSource::team_context`] 异步求值（读档案、读运行时），供
/// [`TeamContextCache::refresh`] 刷新缓存；[`TeamContextSource::snapshot`] 同步查当前快照，供
/// 静态段闭包读取。实现方通常让 `snapshot` 直接读自己持有的 [`TeamContextCache`]。
pub trait TeamContextSource: Send + Sync {
    /// 给定会话是某团队 leader 时返回团队名与名册行；否则返回 `None`。
    ///
    /// # 错误
    ///
    /// 档案或运行时读失败按对应层给出的错误返回；调用方据此决定是保留旧快照还是清空。
    fn team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamContextAttachment>, AgentCoordinationError>>;

    /// 同步读取该会话的当前快照；没有缓存时返回 `None`。
    ///
    /// 静态段闭包不能 `await`，只能从这里取；实现方负责在名册变化后刷新（见模块文档）。
    fn snapshot(&self, session_id: &SessionId) -> Option<TeamContextAttachment>;
}

/// 进程内的团队上下文快照：按会话索引，供静态段同步读取。
///
/// 缓存不是事实源，只是"上一次求值的结果"：名册、颜色或状态变化后必须重新
/// [`TeamContextCache::refresh`]，否则静态段会继续注入旧名册。锁只保护一次查表/替换，临界区
/// 不跨 `await`。
#[derive(Debug, Default)]
pub struct TeamContextCache {
    /// 按 leader 会话索引的快照。
    entries: RwLock<HashMap<SessionId, TeamContextAttachment>>,
}

impl TeamContextCache {
    /// 构造一个空缓存。
    pub fn new() -> Self {
        Self::default()
    }

    /// 读取一个会话的快照（克隆）；没有缓存时返回 `None`。
    pub fn get(&self, session_id: &SessionId) -> Option<TeamContextAttachment> {
        self.read().get(session_id).cloned()
    }

    /// 写入（或替换）一个会话的快照。
    pub fn set(&self, session_id: SessionId, attachment: TeamContextAttachment) {
        self.write().insert(session_id, attachment);
    }

    /// 清掉一个会话的快照；返回它之前是否存在。
    pub fn clear(&self, session_id: &SessionId) -> bool {
        self.write().remove(session_id).is_some()
    }

    /// 清空全部快照（代次退出时用）。
    pub fn clear_all(&self) {
        self.write().clear();
    }

    /// 重新求值一个会话并刷新缓存：求值到 `Some` 就写入，`None` 就清掉旧条目。
    ///
    /// 这是"调用方刷新缓存"的唯一入口：它保证"会话不再是 leader"时旧名册不会继续注入。
    ///
    /// # 错误
    ///
    /// 原样返回 [`TeamContextSource::team_context`] 的错误，**不动**缓存——求值失败时保留上一次
    /// 成功的快照比清空更安全，调用方可以重试。
    pub async fn refresh(
        &self,
        source: &dyn TeamContextSource,
        session_id: &SessionId,
    ) -> Result<(), AgentCoordinationError> {
        match source.team_context(session_id).await? {
            Some(attachment) => {
                self.set(session_id.clone(), attachment);
                Ok(())
            }
            None => {
                self.clear(session_id);
                Ok(())
            }
        }
    }

    /// 取读锁；中毒后沿用内部数据（缓存只是快照，不需要把"别人恐慌过"放大成失败）。
    fn read(&self) -> RwLockReadGuard<'_, HashMap<SessionId, TeamContextAttachment>> {
        self.entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 取写锁；中毒处置同 [`TeamContextCache::read`]。
    fn write(&self) -> RwLockWriteGuard<'_, HashMap<SessionId, TeamContextAttachment>> {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 注册静态段与序列化服务；返回注销静态段用的句柄。
///
/// 两步都按代次登记，且都**只允许一次**：同一服务上第二次调用返回
/// [`AgentCoordinationError::Internal`]（契约没有注销序列化服务的接口，重复登记只能拒绝）。
/// 静态段注册失败时序列化服务已登记、无法撤回，本函数同样返回 `Internal` 并保留这一事实——
/// 下一次 [`register`] 会因序列化服务重复而失败，因此不会出现"两个静态段共用一组序列化器"。
///
/// # 错误
///
/// - 序列化服务已登记、静态段名已被占用：`Internal`（固定说明，不含上游自由文本）。
pub fn register(
    attachments: &ContextAttachmentsService,
    teams: Arc<dyn TeamContextSource>,
) -> Result<AttachmentSectionHandle, AgentCoordinationError> {
    attachments
        .api
        .register_attachment_serialize_service(
            AttachmentType::TeamContext,
            Box::new(TeamContextSerializer),
        )
        .map_err(|_| AgentCoordinationError::Internal {
            detail: ALREADY_REGISTERED.to_owned(),
        })?;
    let provider: Arc<StaticAttachmentProvider> =
        Arc::new(
            move |context: &AttachmentContext| match teams.snapshot(&context.session_id) {
                Some(payload) => vec![Attachment {
                    r#type: AttachmentType::TeamContext,
                    content: Arc::new(payload),
                }],
                None => Vec::new(),
            },
        );
    attachments
        .api
        .register_static_section(SECTION_NAME, provider)
        .map_err(|_| AgentCoordinationError::Internal {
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
/// 1. **序列化服务留在这一代里**：契约没有注销 `AttachmentType::TeamContext` 序列化器的接口，
///    因此同一 `ContextAttachmentsService` 上再也 [`register`] 不成功（第二次调用返回
///    [`AgentCoordinationError::Internal`]）。代次退出时应当丢弃整个附件服务；只要它还在，下一次
///    注册就必须换服务的代次，而不是重试同一个。
/// 2. **缓存要清空**：静态段注销后不会再有请求求值本段，但 [`TeamContextCache`] 仍持有名册快照，
///    持有它的组件（协调器的 source）在代次退出时必须把它丢掉或 [`TeamContextCache::clear_all`]，
///    否则下一个代次读到的是上一代的成员名册。
pub fn unregister(attachments: &ContextAttachmentsService, handle: AttachmentSectionHandle) {
    let _ = attachments.api.unregister_static_section(handle);
}

/// 生产装配用的团队上下文来源：异步求值读档案与运行时，同步快照读协调器的缓存。
///
/// 它就是 [`TeamCoordinator`](super::TeamCoordinator) 的 `TeamPorts::team_context` 的实现，同时
/// 也是静态段注册时交给 [`register`] 的 `Arc<dyn TeamContextSource>`：
///
/// - [`TeamContextSource::team_context`]：按 leader 会话找到团队，把名册逐行求值成
///   [`TeamContextAttachment`]。这是**唯一**的求值点，协调器在 `create_team` / `create_member` /
///   `restore_team_context` 之后用它刷新缓存。
/// - [`TeamContextSource::snapshot`]：同步读**共享的** [`TeamContextCache`]。缓存只有一个持有者
///   （装配创建的 `Arc`），协调器与求值端口共用它——两边各造一份会让静态段永远读到空缓存。
///
/// # 尽力而为
///
/// 静态段不参与请求成败：缓存里没有该会话的条目时[`snapshot`] 返回 `None`，静态段因此**不产出
/// 附件**（普通会话、成员会话与还没建过团队的 leader 都属于这一类）。条目过期（成员派生失败、
/// 名册被别的写者改过）时注入的是上一次快照；下一次刷新会把它改回来。静态段从不因为"名册可能
/// 不是最新"而拒绝请求，也不在这里做 I/O。
///
/// [`snapshot`]: TeamContextSource::snapshot
pub struct CoordinatorTeamContext {
    /// 团队档案层：求值时读名册。
    archive: Arc<dyn TeamArchive>,
    /// 代理运行时服务：求值时把成员的档案状态与运行时的对外状态合并。
    runtime: Arc<AgentRuntimeService>,
    /// 与协调器共享的名册快照缓存。
    cache: Arc<TeamContextCache>,
}

impl CoordinatorTeamContext {
    /// 用档案层、运行时服务与**共享的**缓存构造求值来源。
    ///
    /// `cache` 必须与 [`TeamCoordinator::with_cache`](super::TeamCoordinator::with_cache) 用的是同一
    /// 个实例：协调器往它写，静态段从它读。
    pub fn new(
        archive: Arc<dyn TeamArchive>,
        runtime: Arc<AgentRuntimeService>,
        cache: Arc<TeamContextCache>,
    ) -> Self {
        Self {
            archive,
            runtime,
            cache,
        }
    }
}

impl TeamContextSource for CoordinatorTeamContext {
    /// 见 [`TeamContextSource::team_context`]：会话不是任何团队的 leader 时返回 `Ok(None)`。
    ///
    /// 状态口径与成员详情一致：运行时明确回答"实例不在"（`NotFound`/`Disposed`）时退回档案状态，
    /// 其余运行读失败照实上抛（那是可诊断的上游故障，不该被说成"没有团队上下文"）。
    fn team_context<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<TeamContextAttachment>, AgentCoordinationError>> {
        Box::pin(async move {
            let manifests = self.archive.list().await?;
            let Some(manifest) = manifests
                .into_iter()
                .find(|manifest| manifest.leader_session.as_ref() == Some(session_id))
            else {
                return Ok(None);
            };
            let mut member_lines = Vec::with_capacity(manifest.members.len());
            for member in &manifest.members {
                let member_session = SessionId::from(member.member_agent_id.as_str());
                let status = match self.runtime.api.status(&member_session) {
                    Ok(snapshot) => observed_status(snapshot.agent_state.status, member.status),
                    Err(AgentError::NotFound | AgentError::Disposed) => member.status,
                    Err(error) => return Err(crate::error::agent_error(error)),
                };
                member_lines.push(member_line(&member.name, member.color.as_deref(), status));
            }
            Ok(Some(TeamContextAttachment {
                team_name: manifest.name,
                member_lines,
            }))
        })
    }

    /// 见 [`TeamContextSource::snapshot`]：只查共享缓存，不做 I/O。
    fn snapshot(&self, session_id: &SessionId) -> Option<TeamContextAttachment> {
        self.cache.get(session_id)
    }
}

/// 把 [`TeamContextAttachment`] 渲染成一行成员文本：`- 名字 (颜色, 状态)`。
///
/// 颜色缺失时写 `default`；状态用契约的 `snake_case` 名字（`running` / `idle` /
/// `shutdown_requested`），与档案里的取值一致。行内不含路径与会话标识。
pub fn member_line(name: &str, color: Option<&str>, status: MemberStatus) -> String {
    let color = color.unwrap_or("default");
    format!("- {name} ({color}, {})", status_name(status))
}

/// 成员状态的固定文本名，与档案的 `snake_case` 取值一致。
fn status_name(status: MemberStatus) -> &'static str {
    match status {
        MemberStatus::Running => "running",
        MemberStatus::Idle => "idle",
        MemberStatus::ShutdownRequested => "shutdown_requested",
    }
}

/// `AttachmentType::TeamContext` 的序列化服务：一条正文本消息。
///
/// 见模块文档：正文必须是文本块而不是附件块，否则模型接入层会拒绝整次请求。
struct TeamContextSerializer;

impl AttachmentSerializeService for TeamContextSerializer {
    fn serialize_attachment(&self, attachment: &Attachment) -> Result<Message, SessionError> {
        if attachment.r#type != AttachmentType::TeamContext {
            return Err(SessionError::InvalidInput(WRONG_PAYLOAD.to_owned()));
        }
        let payload = attachment
            .content
            .downcast_ref::<TeamContextAttachment>()
            .ok_or_else(|| SessionError::InvalidInput(WRONG_PAYLOAD.to_owned()))?;
        Ok(render_message(payload))
    }
}

/// 把载荷渲染成一条附件类别的用户消息；正文是固定表头 + 团队名 + 逐行成员。
///
/// 全部文本是英文：静态段直接进入模型上下文，与工具描述、拒绝文案保持同一种语言。
fn render_message(payload: &TeamContextAttachment) -> Message {
    let mut text = String::from(HEADER);
    text.push_str(TEAM_LABEL);
    text.push_str(&payload.team_name);
    text.push('\n');
    for line in &payload.member_lines {
        text.push_str(line);
        text.push('\n');
    }
    let id = uuid::Uuid::new_v4().to_string();
    Message {
        id: MessageId(id.clone()),
        uuid: id,
        role: MessageRole::User,
        kind: MessageKind::Attachment,
        content: vec![MessageBlock::Text(text)],
        timestamp: chrono::Utc::now().to_rfc3339(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
        is_persist: true,
        is_mute: false,
        meta: Default::default(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/attachments/tests.rs"]
mod tests;
