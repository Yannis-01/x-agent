//! 团队存活状态的附件：把成员的当前阶段与存活观测注入本轮上下文。
//!
//! # 时机与数据源
//!
//! 只在 `AttachmentCollectPhase::ContextAssembly` 动作：此时上下文即将组装（紧接静态附件段求值
//! 之前），leader 能在本轮请求里看到"谁还在跑、谁已经失联"。数据源只有两个端口：
//!
//! 1. 团队端口（经 [`IdentitySource`] 收窄）：按 `payload.session_id` 反查团队名——没有团队身份时
//!    什么都不做。leader 与成员都由同一次反查回答（成员读归属指针，leader 按档案的
//!    `leader_session` 反查）；
//! 2. [`AgentTeam::check_heartbeat`]：按团队名对每个在册成员做一次存活观测（只读，不写心跳文件、
//!    不因为判定失联就终止成员）。
//!
//! 返回空报告（团队没有成员）时不追加附件：空段不会往请求里塞一条空消息。
//!
//! # 团队不存在是静默的
//!
//! 身份反查得到的团队可能已经在两次调用之间被解散。此时 `check_heartbeat` 返回
//! [`AgentTeamError::TeamNotFound`]：这是**预期内的竞态**，不是故障，[`collect`] 直接
//! 返回 `Ok(())`、不追加附件、也不记日志。其余失败（档案、运行时）交给调用方，Mapper 记一条只带
//! 稳定错误码的 WARN 后继续本轮收集。
//!
//! # 附件内容
//!
//! 收集时就把 [`TeammateHeartbeatAttachment`] 渲染成文本（表头 + 团队 + 每个成员一行），附件以
//! `teammate_heartbeat_status` 为提供方类型、只保存这一份文本。本模块为它提供的序列化服务
//! （见 [`serializer`]）把这段文本作为一条用户侧文本消息发给模型；附件服务对未登记序列化服务
//! 的附件不做转换，这样的附件不会进入模型请求。

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, RwLock};

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{AgentTeam, LivenessReport, MemberPhase};
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSerializeService,
    attachment_subtype,
};
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};
use subagent_contracts::BoxFuture;

use super::IdentitySource;

/// 存活状态表头：说明这段内容是团队成员的存活观测。
///
/// 这是**模型可见**的文本，与工具载荷、拒绝文案同语言（英文）；模块内的中文叙述只写给维护者。
const HEADER: &str = "Teammate heartbeat status:\n";
/// 团队名那一行的固定前缀。
const TEAM_LABEL: &str = "team: ";
/// 存活着的成员行。
const ALIVE_LABEL: &str = "alive";
/// 判定失联的成员行。
const UNALIVE_LABEL: &str = "not alive";

/// 团队存活状态附件的载荷（写进转录时序列化为纯文本）。
///
/// 载荷带团队名与每个成员的观测报告；报告来自存活判定层，不携带路径或消息正文。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeammateHeartbeatAttachment {
    /// 团队名，序列化后写在表头下方。
    pub team_name: String,
    /// 每个在册成员一条观测，顺序由团队档案的名册顺序决定。
    pub reports: Vec<LivenessReport>,
}

/// 存活巡检端口：只暴露 [`AgentTeam::check_heartbeat`] 一个动作。
///
/// 适配层的 Mapper 只需要这一个动作；把整条 [`AgentTeam`] 端口收窄成它，测试替身就不必实现
/// 其余十二个方法。生产实现是 [`TeamHeartbeat`]（转发给团队端口）。
pub(crate) trait HeartbeatSource: Send + Sync {
    /// 对一支团队的每个在册成员做一次存活观测。
    fn check_heartbeat<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentTeamError>>;
}

/// [`HeartbeatSource`] 的生产实现：转发给团队端口。
struct TeamHeartbeat {
    /// 团队端口；装配在 `apply` 里把同一个实例交给协调器与这里。
    team: Arc<dyn AgentTeam>,
}

impl HeartbeatSource for TeamHeartbeat {
    /// 见 [`AgentTeam::check_heartbeat`]。
    fn check_heartbeat<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<LivenessReport>, AgentTeamError>> {
        self.team.check_heartbeat(team_name)
    }
}

/// 造一份 `teammate_heartbeat_status` 附件的序列化服务，交给父模块登记。
///
/// 内容是收集时渲染好的文本，所以与父模块的文本序列化服务是同一份实现。
pub(crate) fn serializer() -> Box<dyn AttachmentSerializeService> {
    super::text_serializer()
}

/// 按 `ContextAssembly` 的收集载荷追加一个存活状态附件；没有可注内容时保持载荷不变。
///
/// 团队不存在（身份反查之后被解散）与没有团队身份都是 `Ok(())` 且不追加，后者也不记日志。
///
/// # 错误
///
/// 原样返回 [`IdentitySource::resolve_identity`] 或 [`HeartbeatSource::check_heartbeat`] 的其余
/// 错误；Mapper 负责降级（记 WARN 后继续）。
/// 上次注入的存活状态指纹：成员名、阶段、是否存活、是否已超阈值。
///
/// 故意不包含 `stale_for_ms` 的毫秒数：失联时长持续增长不算状态变化，只有跨过阈值
/// （`None` ↔ `Some`）才需要再注入一次。
type HeartbeatFingerprint = Vec<(String, MemberPhase, bool, bool)>;

/// 每个会话上次注入的存活状态，用来避免状态未变时每轮重复追加附件。
#[derive(Default)]
pub(crate) struct HeartbeatStateCache {
    /// 会话标识 → 上次注入的指纹。
    last: RwLock<HashMap<String, HeartbeatFingerprint>>,
}

impl HeartbeatStateCache {
    /// 清掉某个会话的指纹；团队不存在或没有成员时调用。
    fn forget(&self, session_id: &str) {
        let mut last = self
            .last
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        last.remove(session_id);
    }

    /// 记录并返回是否需要注入：与上次相同返回 `false`，首次或变化返回 `true`。
    fn record_if_changed(&self, session_id: &str, fingerprint: HeartbeatFingerprint) -> bool {
        let mut last = self
            .last
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.get(session_id) == Some(&fingerprint) {
            return false;
        }
        last.insert(session_id.to_owned(), fingerprint);
        true
    }
}

/// 从观测报告算出状态指纹，保持名册顺序。
fn fingerprint(reports: &[LivenessReport]) -> HeartbeatFingerprint {
    reports
        .iter()
        .map(|report| {
            (
                report.member_name.clone(),
                report.phase,
                report.alive,
                report.stale_for_ms.is_some(),
            )
        })
        .collect()
}

pub(crate) async fn collect(
    identity: &dyn IdentitySource,
    team: &dyn HeartbeatSource,
    cache: &HeartbeatStateCache,
    payload: &mut AttachmentCollectPayload,
) -> Result<(), AgentTeamError> {
    if !matches!(
        payload.phase,
        AttachmentCollectPhase::ContextAssembly { .. }
    ) {
        return Ok(());
    }
    let session_id = payload.session_id.clone();
    let session_id = payload.session_id.to_string();
    let Some(identity) = identity.resolve_identity(&payload.session_id).await? else {
        return Ok(());
    };
    let reports = match team.check_heartbeat(&identity.team_name).await {
        Ok(reports) => reports,
        // 身份反查之后团队被解散：预期内的竞态，静默跳过（见模块文档）。
        Err(AgentTeamError::TeamNotFound { .. }) => {
            cache.forget(&session_id);
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if reports.is_empty() {
        cache.forget(&session_id);
        return Ok(());
    }
    if !cache.record_if_changed(&session_id, fingerprint(&reports)) {
        // 状态与上次注入相同：不重复追加，避免每轮上下文膨胀。
        return Ok(());
    }
    // 附件只保存渲染好的文本：界面上按文本片段显示，发给模型的消息由序列化服务从它得到。
    let attachment = TeammateHeartbeatAttachment {
        team_name: identity.team_name,
        reports,
    };
    payload.attachments.push(AttachmentMessage::text(
        attachment_subtype::TEAMMATE_HEARTBEAT_STATUS,
        render_text(&attachment),
    ));
    Ok(())
}

/// 把存活状态 Mapper 挂到本次代次的 `context/attachments` waterfall 上。
///
/// 监听器是全局的：它可以看见所有会话的收集事件，处理器按会话身份决定注不注。
///
/// # 错误
///
/// 监听器登记失败返回 [`io::Error`]，由装配决定降级方式。
pub(crate) fn register(
    context: &PluginRunContext,
    identity: Arc<dyn IdentitySource>,
    team: Arc<dyn AgentTeam>,
) -> Result<(), io::Error> {
    let team: Arc<dyn HeartbeatSource> = Arc::new(TeamHeartbeat { team });
    let cache = Arc::new(HeartbeatStateCache::default());
    context
        .on(
            Listener::<AttachmentCollectEvent>::mapper(move |_, mut payload| {
                let identity = Arc::clone(&identity);
                let team = Arc::clone(&team);
                let cache = Arc::clone(&cache);
                async move {
                    if let Err(error) = collect(
                        identity.as_ref(),
                        team.as_ref(),
                        cache.as_ref(),
                        &mut payload,
                    )
                    .await
                    {
                        agent_telemetry::event!(
                            Warn,
                            "the teammate heartbeat attachment could not be collected",
                            session_id = &payload.session_id,
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            session_id = %payload.session_id,
                            code = error.code(),
                            "the teammate heartbeat attachment could not be collected"
                        );
                    }
                    Ok(payload)
                }
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(|_| io::Error::other("the teammate heartbeat mapper could not be registered"))
}

/// 把载荷渲染成附件文本；正文是固定表头 + 团队 + 每个成员一行。
pub(crate) fn render_text(payload: &TeammateHeartbeatAttachment) -> String {
    let mut text = String::from(HEADER);
    text.push_str(TEAM_LABEL);
    text.push_str(&payload.team_name);
    text.push('\n');
    for report in &payload.reports {
        text.push_str(&report_line(report));
        text.push('\n');
    }
    text
}

/// 一个成员的观测行：成员名、阶段、存活与否；失联时带上超过阈值的时长。
fn report_line(report: &LivenessReport) -> String {
    let phase = phase_name(report.phase);
    let liveness = if report.alive {
        ALIVE_LABEL.to_owned()
    } else {
        UNALIVE_LABEL.to_owned()
    };
    match report.stale_for_ms {
        Some(stale) => format!(
            "- {}: {phase} ({liveness} for {stale} ms)",
            report.member_name
        ),
        None => format!("- {}: {phase} ({liveness})", report.member_name),
    }
}

/// 成员阶段的固定文本名，与契约的 `snake_case` 序列化一致。
fn phase_name(phase: MemberPhase) -> &'static str {
    match phase {
        MemberPhase::Spawning => "spawning",
        MemberPhase::Querying => "querying",
        MemberPhase::ToolRunning => "tool_running",
        MemberPhase::Idle => "idle",
        MemberPhase::Terminating => "terminating",
        MemberPhase::Crashed => "crashed",
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/team/attachments/heartbeat/tests.rs"]
mod tests;
