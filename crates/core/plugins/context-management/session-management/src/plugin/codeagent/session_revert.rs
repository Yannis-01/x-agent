//! `session-revert` 的 Cordis 适配入口：把 SessionRevert 绑定进 `SessionRevertService`，把
//! `RevertEventPort` 映射到 `session-management/message/removed` 与 `session-management/session/reverted` 事件总线，并接线三处触发方：
//! engine Stop hook（`agent-runtime/loop-stage` 的 `TurnEnd`）、compact 开始/结束事件（切换
//! 压缩期门控）与 HTTP `POST /api/v1|v2/session/{sessionID}/revert`。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明依赖 → `apply` 装配业务实例并发布服务；调用方只依赖
//! 契约即可按 `SessionRevertService::NAME` 解析。
//!
//! 依赖装配（缺席时的行为）：
//! - 必需：会话（视图读写）、session-history（文件回退编排与检查点分发）、转录（token 补偿）；
//! - 可选：agent-runtime（busy 短路，缺席按不忙）、compact（`summarize` 区间压缩）、
//!   选模（压缩请求的模型）、子代理端口与会话元数据（回退后的子代理回退标记，缺席时整段空操作）、
//!   HTTP 服务（回退端点）。
//!
//! 监听器约定：engine 与 compact 都在别的代次发布事件，因此监听器一律用
//! [`ListenerOptions::global`] 注册；监听器错误不上抛——业务侧的失败只记 warn。

use std::convert::Infallible;
use std::io;
use std::sync::Arc;

use super::session_view::{SessionProjection, session_projection};
use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Path, StatusCode};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeService, LoopStage, LoopStageNotification,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::file_backup::DiffStats;
use context_management_contracts::session::service::session_revert::{
    MessageRemovedEvent, SessionRevertedEvent,
};
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionHistoryService, SessionRevertService,
    SessionService,
};
use context_management_contracts::session::session_revert::{
    MessageRemovedPayload, RevertError, RevertInfo, RevertOperation, RevertResult,
    SessionRevertApi, SessionRevertParams, SessionRevertedPayload,
};
use context_management_contracts::session_management::service::compact::{
    CompactService, CompactionEndedEvent, CompactionStartedEvent,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{CheckpointId, SessionId};
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service,
};
use core_runtime_services::http_server::HttpServerService;
use core_wire::requests::session::{
    SessionRevertBody, SessionRevertPath, SessionRevertRequestOperation,
};
use core_wire::responses::session::SessionRevert as WireRevert;
use model_selection_contracts::services::ModelSelector;
use subagent_contracts::SubagentService;

use crate::codeagent::event_envelope::{envelope_for, public_envelope_for, unpack};
use crate::codeagent::session_revert::{RevertEventPort, SessionRevert};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_revert";

/// 注册的 API 版本前缀：v1 与 v2 的回退端点参数与响应格式相同。
const VERSIONS: [&str; 2] = ["/api/v1", "/api/v2"];

/// `session-revert` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum SessionRevertPluginError {
    /// Cordis 资源登记失败。
    #[error("session-revert resource registration failed")]
    Resource(#[from] ResourceError),
    /// 依赖服务不可用。
    #[error("session-revert dependency unavailable")]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    /// HTTP 端点注册失败。
    #[error("session-revert http endpoint registration failed")]
    Http(#[from] io::Error),
}

/// `session-revert` 插件的 Cordis 入口。
pub struct SessionRevertPlugin;

impl Plugin for SessionRevertPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = SessionRevertPluginError;

    fn name(&self) -> &str {
        SessionRevertService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<SessionService>()
            .require::<SessionHistoryService>()
            .require::<TranscriptService>()
            .optional::<AgentRuntimeService>()
            .optional::<CompactService>()
            .optional::<ModelSelector>()
            .optional::<SubagentService>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = ctx.service_snapshot::<SessionService>()?;
        let history = ctx.service_snapshot::<SessionHistoryService>()?;
        let transcript = ctx.service_snapshot::<TranscriptService>()?;
        let events: Arc<dyn RevertEventPort> = Arc::new(CordisRevertEvents {
            ctx: ctx.context().clone(),
        });
        let mut revert = SessionRevert::new(session, history, events, transcript);
        // 可选依赖按在场装配：缺席时对应能力降级（不短路 / 返回内部错误），不阻塞服务发布。
        if let Ok(agent_runtime) = ctx.service_snapshot::<AgentRuntimeService>() {
            revert = revert.with_agent_runtime(agent_runtime);
        }
        if let Ok(compact) = ctx.service_snapshot::<CompactService>() {
            revert = revert.with_compact(compact);
        }
        if let Ok(model_selector) = ctx.service_snapshot::<ModelSelector>() {
            revert = revert.with_model_selector(model_selector);
        }
        // 子代理端口用来枚举「锚点之后派发的子会话」，回退时连带撤销它们的文件变更。
        if let Ok(coordination) = ctx.service_snapshot::<SubagentService>() {
            revert = revert.with_subagent_scope(coordination);
        }
        let revert = Arc::new(revert);
        mount_session_cleanup(&ctx, &revert)?;

        // engine Stop hook：TurnEnd 时对会话最后一条消息落检查点。
        let turn_end = Arc::clone(&revert);
        ctx.on(Listener::<LoopStageEvent>::new(
            move |_ctx, notification: EventEnvelope<LoopStageNotification>| {
                let turn_end = Arc::clone(&turn_end);
                async move {
                    if notification.properties.stage == LoopStage::TurnEnd {
                        let step_id = notification
                            .properties
                            .turn_id
                            .as_ref()
                            .map(|turn_id| turn_id.to_string());
                        // 失败已在业务侧按 warn 降级，监听器恒成功，不把 engine 带崩。
                        turn_end
                            .on_turn_end(&notification.properties.session_id, step_id)
                            .await;
                    }
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))?;

        // compact 门控：压缩期间为非用户检查点让路（防读到半替换的消息数组）。
        let compact_started = Arc::clone(&revert);
        ctx.on(
            Listener::<CompactionStartedEvent>::new(move |_ctx, _payload| {
                let compact_started = Arc::clone(&compact_started);
                async move {
                    compact_started.set_compact_in_progress(true);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;
        let compact_ended = Arc::clone(&revert);
        ctx.on(
            Listener::<CompactionEndedEvent>::new(move |_ctx, _payload| {
                let compact_ended = Arc::clone(&compact_ended);
                async move {
                    compact_ended.set_compact_in_progress(false);
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )?;

        // HTTP 服务可选：没有它时插件只提供会话回退服务。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            register_http(&ctx, &registrar, Arc::clone(&revert))?;
        }

        ctx.provide(Arc::new(SessionRevertService {
            api: Box::new((*revert).clone()),
        }))?;
        Ok(())
    }
}

/// 会话关闭或删除后回收回退插件的会话级锁槽位与 pending 标记。
fn mount_session_cleanup(
    ctx: &PluginRunContext,
    revert: &Arc<SessionRevert>,
) -> Result<(), ResourceError> {
    let closed = Arc::clone(revert);
    ctx.on(
        Listener::<SessionClosedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let revert = Arc::clone(&closed);
            async move {
                revert.forget_session(&session_id);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    let deleted = Arc::clone(revert);
    ctx.on(
        Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let revert = Arc::clone(&deleted);
            async move {
                revert.forget_session(&session_id);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

/// 注册 `POST /api/v{1,2}/session/{sessionID}/revert`：body 为 `SessionRevertRequest`，
/// 响应为契约的 `Session`（`revert` 嵌套在会话对象内）。
fn register_http(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    revert: Arc<SessionRevert>,
) -> io::Result<()> {
    for prefix in VERSIONS {
        let path = format!("{prefix}/session/{{sessionID}}/revert");
        let revert = Arc::clone(&revert);
        http.register(
            ctx,
            Method::POST,
            &path,
            move |Path(SessionRevertPath { session_id }): Path<SessionRevertPath>,
                  Json(body): Json<SessionRevertBody>| {
                let revert = Arc::clone(&revert);
                async move { revert_endpoint(revert, session_id, body).await }
            },
        )?;
    }
    Ok(())
}

/// 回退端点：错误按 NotFound→404、Busy→409、其余→500 映射。
///
/// 忙会话在 HTTP 侧直接返回 409（业务层随后还会在锁内再确认一次），避免调用方把“被跳过的
/// 回退”当成成功；业务层的 busy 短路仍返回原会话响应，不产生任何副作用。
async fn revert_endpoint(
    revert: Arc<SessionRevert>,
    session_id: String,
    body: SessionRevertBody,
) -> Result<Json<SessionProjection>, ApiError> {
    let session_id = SessionId::from(session_id);
    if revert.is_busy(&session_id) {
        return Err(busy_error());
    }
    let part_id = body.part_id.clone();
    let result = revert
        .revert_session(SessionRevertParams {
            session_id,
            message_id: context_management_contracts::session::MessageId(body.message_id),
            part_id: body.part_id.map(CheckpointId::from),
            operation: Some(operation_from_request(body.operation)),
            feedback: body.feedback,
        })
        .await
        .map_err(revert_error)?;
    Ok(Json(revert_response(result, part_id)))
}

/// 忙会话的 HTTP 错误：409 conflict。
fn busy_error() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        ApiErrorCode::Conflict,
        "session is busy",
    )
    .unwrap_or_else(|_| ApiError::internal("session is busy"))
}

/// 回退结果的响应投影：契约响应是 `Session`，回退详情放在会话对象的 `revert` 字段。
fn revert_response(result: RevertResult, part_id: Option<String>) -> SessionProjection {
    session_projection(&result.session).with_revert(revert_info_response(result.revert, part_id))
}

fn revert_info_response(info: RevertInfo, part_id: Option<String>) -> WireRevert {
    WireRevert {
        message_id: info.message_id.0,
        part_id: part_id.filter(|id| !id.is_empty()),
        operation: Some(operation_wire_name(info.operation).into()),
        removed_message_ids: Some(
            info.removed_message_ids
                .into_iter()
                .map(|id| id.0)
                .collect(),
        ),
        diff: info.diff.as_ref().map(diff_wire_text),
        snapshot: None,
        summary_message_ids: None,
    }
}

/// 契约的 `revert.diff` 是字符串；把文件变更统计序列化为 JSON 字符串，保留结构化统计。
fn diff_wire_text(stats: &DiffStats) -> String {
    serde_json::json!({
        "filesChanged": stats
            .files_changed
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<String>>(),
        "insertions": stats.insertions,
        "deletions": stats.deletions,
    })
    .to_string()
}

/// 对外 API 的 operation 名称（与 `SessionRevertRequestOperation` 的 serde 名一致）。
fn operation_wire_name(operation: RevertOperation) -> &'static str {
    match operation {
        RevertOperation::Both => "both",
        RevertOperation::Code => "code",
        RevertOperation::Conversation => "conversation",
        RevertOperation::Summarize => "summarize",
        RevertOperation::SummarizeUpTo => "summarize_up_to",
    }
}

/// 请求里的 operation 缺省为 `both`。
fn operation_from_request(operation: Option<SessionRevertRequestOperation>) -> RevertOperation {
    match operation {
        None => RevertOperation::Both,
        Some(SessionRevertRequestOperation::Both) => RevertOperation::Both,
        Some(SessionRevertRequestOperation::Conversation) => RevertOperation::Conversation,
        Some(SessionRevertRequestOperation::Code) => RevertOperation::Code,
        Some(SessionRevertRequestOperation::Summarize) => RevertOperation::Summarize,
        Some(SessionRevertRequestOperation::SummarizeUpTo) => RevertOperation::SummarizeUpTo,
    }
}

/// 回退错误到 HTTP 错误的映射：NotFound→404、Busy→409、其余→500。
///
/// `Busy` 分支是契约完备性映射：端点已在进入编排前用 [`SessionRevert::is_busy`] 预检，
/// 业务层自身不再以错误形式报告忙会话。
fn revert_error(error: RevertError) -> ApiError {
    match error {
        RevertError::NotFound(message) => ApiError::not_found("session.revert_not_found", message),
        RevertError::Busy(_) => busy_error(),
        RevertError::Write(message) | RevertError::Io(message) | RevertError::Internal(message) => {
            ApiError::internal(message)
        }
    }
}

/// 把 `RevertEventPort` 映射到公共事件总线。
struct CordisRevertEvents {
    ctx: Context,
}

impl CordisRevertEvents {
    fn emit<E: Event>(&self, payload: E::Args) {
        if let Err(_publish) = self.ctx.emit::<E>(payload) {
            agent_telemetry::event!(Warn, "session_revert_event_emit_failed");
            tracing::warn!(
                target: LOG_TARGET,
                event = E::NAME,
                "error.type" = "publish",
                "session_revert_event_emit_failed"
            );
        }
    }
}

impl RevertEventPort for CordisRevertEvents {
    fn message_removed<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: MessageRemovedPayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // 消息移除是对外事实：`message.removed` 由读侧翻译，信封可见性设为对外。
            self.emit::<MessageRemovedEvent>(public_envelope_for::<MessageRemovedEvent, _>(
                session_id, payload,
            ));
        })
    }

    fn session_reverted<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionRevertedPayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.emit::<SessionRevertedEvent>(public_envelope_for::<SessionRevertedEvent, _>(
                session_id, payload,
            ));
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_revert/http.rs"]
mod http_tests;
