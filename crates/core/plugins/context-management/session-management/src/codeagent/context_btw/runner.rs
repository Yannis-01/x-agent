//! `context-btw` 的核心：装配（模型 + 请求上下文）与一次单轮无工具模型往返。
//!
//! 一次旁路提问分三步：取会话当前模型 → 取该修订的请求快照 → 发一次 [`AdapterCall`] 并把终态
//! 判别成 [`BtwReply`] 或 [`BtwError`]。
//!
//! # 装配取舍
//!
//! - 模型按会话解析（选模服务的当前模型 → 转录里保存的模型 → 初始模型），与主循环同一口径；
//!   解析不到按「运行时未就绪」返回 `NoResponse`，不猜部署默认模型（猜错就换了缓存键）。
//! - 请求上下文经 `context` 服务（`get_request_context`）组装：设计稿明确要求「缓存安全参数的
//!   三段前缀经 context 请求上下文重建，不直调 context-prompt」。会话未在上下文服务登记时返回
//!   [`BtwFailure::SessionUnavailable`]，由端点映射 404。
//! - 模型调用在插件代次里发起，带独立取消令牌与时限：取消优先于回复读取，迟到的回复不会写回
//!   任何地方（旁路不写主对话，这一条由「不调用会话写入」保证）。
//! - 两个入口（端点用的 [`ContextBtw::ask`] 与契约方法）都先查会话级缓存：同一问题在 TTL 内
//!   重复提交直接返回上次结果，不组装快照、不发模型分发；新问题覆盖该会话条目。
//!
//! `TODO(subagent)`：设计稿要求经 subagent 插件 `runForkedAgent` 发请求（`maxTurns=1`、
//! `skipTranscript`/`skipCacheWrite`、`canUseTool` deny-all），并复用主线程 stop-hooks 保存的
//! 缓存安全参数快照。本仓 subagent 插件没有该入口，这里直连 `LlmRuntimeService`：只要主循环与
//! 旁路都用同一修订的请求快照，前缀字节就是一致的，差异只在「快照时刻」与「旁路重算时刻」之间
//! 可能夹带新的轮次写入。subagent 落地后替换 [`ContextBtw::dispatch`] 的实现即可。
//!
//! `TODO(session-activity)`：成功往返后设计稿调 `touchSessionActivity`；`SessionApi` 没有该端口，
//! 旁路也不改会话状态，这里只记一条 debug 日志。

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::QuerySource;
use context_management_contracts::SessionId;
use context_management_contracts::context::ContextContext;
use context_management_contracts::context::RequestContext;
use context_management_contracts::context::ViewError;
use context_management_contracts::context::context_btw::{
    BtwCallContext, BtwError, BtwReply, ContextBtwApi,
};
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CallContext, CancellationToken, PluginId, RequestId, SubjectId, TraceId};
use futures_util::StreamExt;
use model_access_contracts::LlmRuntimeService;
use model_access_contracts::inference::{CallFailure, Chunk, ModelReply};
use uuid::Uuid;

use crate::codeagent::model_service::session_model_or_transcript;

use super::cache::SideQuestionCache;
use super::prompt::prepare_question;
use super::request::{
    ReplyExtract, extract_reply, side_question_call, to_normalized_token_usage, tool_attempt_reply,
};
use super::use_count::BtwUseCount;

/// 日志 target。
pub const LOG_TARGET: &str = "codeagent_context_btw";

/// 模型调用上下文里的调用主体插件名。
pub const PLUGIN_NAME: &str = "context-btw";

/// 单次旁路请求的时限：旁路是「快速作答」，超时按模型失败处理，不阻塞主对话。
pub const SIDE_QUESTION_TIMEOUT: Duration = Duration::from_secs(120);

/// 旁路提问的失败：区分「会话不可用」与业务终态，端点据此给出 404 或按判定返回。
#[derive(Clone, Debug, thiserror::Error)]
pub enum BtwFailure {
    /// 会话未在上下文服务登记（或上下文服务缺席）：端点按 404 处理。
    #[error("session context is unavailable for side question")]
    SessionUnavailable,
    /// 业务终态：`Api` / `NoResponse` 按判定返回。
    #[error(transparent)]
    Btw(#[from] BtwError),
}

/// `context-btw` 的业务实现。
///
/// 只持有当前 Cordis 代次：模型服务与上下文服务在调用时解析，因此服务缺席/晚发布都是可降级的
/// 运行状态，而不是装配错误。
#[derive(Clone)]
pub struct ContextBtw {
    /// 当前插件代次：解析模型服务与上下文服务的入口。
    run: PluginRunContext,
    /// 单次旁路请求的时限。
    call_timeout: Duration,
    /// 会话级旁路缓存：同一问题恢复上次结果，不重发模型请求。
    cache: Arc<SideQuestionCache>,
    /// 命令预处理的使用计数（`btwUseCount`）：写用户级全局配置。
    use_count: Arc<BtwUseCount>,
}

impl ContextBtw {
    /// 由当前 Cordis 代次构造；时限取 [`SIDE_QUESTION_TIMEOUT`]。
    pub fn new(run: PluginRunContext) -> Self {
        Self {
            run,
            call_timeout: SIDE_QUESTION_TIMEOUT,
            cache: Arc::new(SideQuestionCache::new()),
            use_count: Arc::new(BtwUseCount::new()),
        }
    }

    /// 换一个时限（测试与宿主调参用）。
    pub fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// 换一份旁路缓存（测试与宿主调参用）。
    pub fn with_cache(mut self, cache: Arc<SideQuestionCache>) -> Self {
        self.cache = cache;
        self
    }

    /// 换一份使用计数（测试与宿主调参用）。
    pub fn with_use_count(mut self, use_count: Arc<BtwUseCount>) -> Self {
        self.use_count = use_count;
        self
    }

    /// 会话关闭或删除：丢弃该会话的旁路回答缓存。
    pub fn forget_session(&self, session_id: &SessionId) {
        self.cache.forget(session_id);
    }

    /// 端点/命令入口：装配请求上下文后回答一次旁路提问。
    ///
    /// 与契约方法的分工：契约方法接收调用方给的快照（便于复用同一修订），本方法自己组装快照
    /// （端点没有别处可拿快照）。
    pub async fn ask(
        &self,
        session_id: &SessionId,
        question: &str,
    ) -> Result<BtwReply, BtwFailure> {
        // 参数无效时连快照都不必组装：空问题不可能有回复，也就不该消耗一次模型调用。
        let Some(question) = prepare_question(question) else {
            return Err(BtwError::NoResponse.into());
        };
        // 命中缓存时连请求快照都不必组装：这正是缓存要省掉的那部分工作。
        if let Some(reply) = self.cached_reply(session_id, question) {
            return Ok(reply);
        }
        let request = self.request_context(session_id).await?;
        let reply = self.answer(session_id, question, &request).await?;
        self.cache_reply(session_id, question, &reply);
        Ok(reply)
    }

    /// 命中缓存时返回上次回复，并记一条 debug（只记会话，不记问题正文与回复内容）。
    ///
    /// 设计把这条路径称为「同一问题的响应被同步恢复」：恢复的是完整响应，`usage` 原样返回。
    fn cached_reply(&self, session_id: &SessionId, question: &str) -> Option<BtwReply> {
        let reply = self.cache.get(session_id, question)?;
        agent_telemetry::event!(Debug, "btw_cache_hit", session_id = session_id.as_str());
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "btw_cache_hit"
        );
        Some(reply)
    }

    /// 写入成功回复：只缓存成功结果，失败的下一次仍重新走模型。
    fn cache_reply(&self, session_id: &SessionId, question: &str, reply: &BtwReply) {
        self.cache.put(session_id, question, reply.clone());
    }

    /// 组装旁路提问用的请求快照：会话当前模型 + 该修订的系统提示段、有效消息与工具清单。
    async fn request_context(&self, session_id: &SessionId) -> Result<RequestContext, BtwFailure> {
        let contexts = self.run.service_snapshot::<ContextService>().map_err(|_| {
            agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                reason = "context_service_absent",
                "error.type" = "service_unavailable",
                "btw_skipped"
            );
            BtwFailure::SessionUnavailable
        })?;
        let handle = self.open_context(&contexts, session_id).await?;
        let Some(model) = session_model_or_transcript(&self.run.context().root(), session_id).await
        else {
            agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                reason = "model_unavailable",
                "btw_skipped"
            );
            return Err(BtwError::NoResponse.into());
        };
        handle
            .get_request_context(
                session_id,
                None,
                model,
                QuerySource(super::request::QUERY_SOURCE.to_owned()),
                None,
            )
            .await
            .map_err(|error| {
                agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = "request_context",
                    "error.type" = "request_context",
                    "btw_skipped"
                );
                match error {
                    ViewError::SessionNotFound => BtwFailure::SessionUnavailable,
                    _ => BtwFailure::Btw(BtwError::NoResponse),
                }
            })
    }

    /// 取会话上下文句柄：已登记的直接复用；未登记时按 transcript 恢复（设计稿的回退路径）。
    ///
    /// 会话上下文由 agentloop 在会话启动时创建，因此「刚建好、还没跑过一轮」的会话没有句柄。
    /// 设计稿对这种会话要求「按同一消息修订重建」，仓内对应的入口是 `create_session_context`
    /// （它会加载已持久化的会话）。该入口对**不存在**的会话会新建，所以先 `open_session` 确认
    /// 会话存在：未知会话仍然按「会话不可用」返回，与 `/context` 端点同一取舍。
    async fn open_context(
        &self,
        contexts: &ContextService,
        session_id: &SessionId,
    ) -> Result<ContextContext, BtwFailure> {
        match contexts.api.get_session_context(session_id).await {
            Ok(Some(handle)) => return Ok(handle),
            Ok(None) => {}
            Err(error) => {
                agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = "context_view",
                    "error.type" = "context_view",
                    "btw_skipped"
                );
                return Err(match error {
                    ViewError::SessionNotFound => BtwFailure::SessionUnavailable,
                    _ => BtwFailure::Btw(BtwError::NoResponse),
                });
            }
        }
        // 没有会话服务时无法确认会话是否存在：不能代建上下文，按会话不可用返回。
        let Ok(sessions) = self.run.service_snapshot::<SessionService>() else {
            agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                reason = "session_service_absent",
                "btw_skipped"
            );
            return Err(BtwFailure::SessionUnavailable);
        };
        sessions
            .api
            .open_session(session_id, None, None)
            .await
            .map_err(|error| {
                agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = "session_open",
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "btw_skipped"
                );
                match error {
                    SessionError::NotFound => BtwFailure::SessionUnavailable,
                    _ => BtwFailure::Btw(BtwError::NoResponse),
                }
            })?;
        match contexts.api.create_session_context(session_id).await {
            Ok(handle) => Ok(handle),
            // 并发请求已抢先打开：回读句柄即可。
            Err(ViewError::SessionAlreadyExists) => contexts
                .api
                .get_session_context(session_id)
                .await
                .ok()
                .flatten()
                .ok_or(BtwFailure::SessionUnavailable),
            Err(_) => {
                agent_telemetry::event!(Debug, "btw_skipped", session_id = session_id.as_str());
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = "context_restore",
                    "error.type" = "context_restore",
                    "btw_skipped"
                );
                Err(BtwFailure::Btw(BtwError::NoResponse))
            }
        }
    }

    /// 一次旁路提问的主体：校验问题 → 构造请求 → 单轮调用 → 判别终态。
    async fn answer(
        &self,
        session_id: &SessionId,
        question: &str,
        request: &RequestContext,
    ) -> Result<BtwReply, BtwError> {
        let Some(question) = prepare_question(question) else {
            return Err(BtwError::NoResponse);
        };
        if self.run.get::<LlmRuntimeService>().is_err() {
            // 运行时未就绪：设计稿按「模型未就绪」返回，不重试也不猜别的模型。
            return Err(BtwError::NoResponse);
        }
        let signal = CancellationToken::new();
        let trace_id = Uuid::new_v4().to_string();
        let reply = match self
            .dispatch(session_id, question, request, &trace_id, &signal)
            .await
        {
            Ok(reply) => reply,
            Err(failure) => return Err(failure.into_btw_error()),
        };
        let usage = to_normalized_token_usage(reply.usage);
        match extract_reply(&reply.content) {
            ReplyExtract::Text(text) => Ok(BtwReply {
                response: text,
                usage,
            }),
            // 违规调工具不算失败：把设计稿的提示文案当作回答交付，用户可据此改述。
            ReplyExtract::ToolAttempt(name) => {
                agent_telemetry::event!(
                    Info,
                    "btw_tool_attempt_rejected",
                    session_id = session_id.as_str(),
                );
                tracing::info!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    tool = %name,
                    "btw_tool_attempt_rejected"
                );
                Ok(BtwReply {
                    response: tool_attempt_reply(&name),
                    usage,
                })
            }
            ReplyExtract::Empty => {
                agent_telemetry::event!(Info, "btw_no_response", session_id = session_id.as_str());
                tracing::info!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = "empty_reply",
                    "btw_no_response"
                );
                Err(BtwError::NoResponse)
            }
        }
    }

    /// 发起并收敛一次模型分发：取消优先，其次时限，最后由终态决定结果。
    async fn dispatch(
        &self,
        session_id: &SessionId,
        question: &str,
        request: &RequestContext,
        trace_id: &str,
        signal: &CancellationToken,
    ) -> Result<ModelReply, DispatchFailure> {
        let service = self
            .run
            .get::<LlmRuntimeService>()
            .map_err(|error| DispatchFailure::Unavailable(format!("{error}")))?;
        let built = side_question_call(
            request,
            question,
            trace_id.to_owned(),
            signal.clone(),
            self.call_timeout,
        );
        let context = self.call_context(session_id, trace_id, signal);
        let prepare_signal = signal.clone();
        let call = service.call_async(move |service, _| async move {
            let api = service
                .bind(context, None)
                .map_err(|error| DispatchFailure::Unavailable(format!("{error}")))?;
            let prepared = api
                .prepare_call(Some(built.options), Some(prepare_signal))
                .await
                .map_err(|error| DispatchFailure::Unavailable(format!("{error}")))?;
            let mut chunks = prepared.stream(built.call);
            while let Some(chunk) = chunks.next().await {
                match chunk {
                    Chunk::Finish(Ok(reply)) => return Ok(reply),
                    Chunk::Finish(Err(failure)) => {
                        return Err(DispatchFailure::Model(Box::<CallFailure>::new(failure)));
                    }
                    _ => {}
                }
            }
            // 流在终态前结束：契约保证补发截断失败终态，走到这里是畸形结果，按无回复处理。
            Err(DispatchFailure::NoTerminal)
        });
        // 服务解析错误与分发终态统一成一层结果，取消与超时在外层处理。
        let dispatch = async move {
            match call.await {
                Ok(outcome) => outcome,
                Err(error) => Err(DispatchFailure::Unavailable(format!("{error}"))),
            }
        };
        // `TODO(session-activity)`：设计稿在成功往返后调 `touchSessionActivity`，见模块文档；
        // 这里只把终态交回调用方。
        tokio::select! {
            biased;
            _ = signal.cancelled() => {
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    reason = "cancelled",
                    "btw_aborted"
                );
                Err(DispatchFailure::Cancelled)
            }
            result = tokio::time::timeout(self.call_timeout, dispatch) => {
                match result {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        tracing::warn!(
                            target: LOG_TARGET,
                            session_id = session_id.as_str(),
                            reason = "timeout",
                            "btw_aborted"
                        );
                        Err(DispatchFailure::Unavailable(
                            "side question timed out".to_owned(),
                        ))
                    }
                }
            }
        }
    }

    /// 模型调用的上下文：以本插件为调用主体，不属于任何轮次，只尝试一次，并带上会话标识与本轮
    /// 取消令牌。
    fn call_context(
        &self,
        session_id: &SessionId,
        trace_id: &str,
        signal: &CancellationToken,
    ) -> CallContext {
        let mut context = CallContext::new(
            RequestId::new(trace_id.to_owned()),
            TraceId::new(trace_id.to_owned()),
            Instant::now() + self.call_timeout,
            SubjectId::from(PLUGIN_NAME),
        );
        context.session_id = Some(session_id.clone());
        context.plugin_id = Some(PluginId::from(PLUGIN_NAME));
        context.cancellation_token = signal.clone();
        context.enforce_model_single_shot();
        context.set_model_max_attempts(NonZeroU32::MIN);
        context
    }
}

impl ContextBtwApi for ContextBtw {
    fn prepare_btw_call(&self, session_id: &SessionId) -> BtwCallContext {
        // AR-BTW-06：`sideQuestionCache` 每次 `/btw` 预处理时清空，仅同一次调用内生效。
        self.cache.forget(session_id);
        // AR-BTW-07：命令预处理递增 `btwUseCount`（用户级全局配置）。
        let count = self.use_count.record(&self.run);
        agent_telemetry::event!(Debug, "btw_call_prepared", session_id = session_id.as_str());
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            count,
            "btw_call_prepared"
        );
        // `BLOCKED(design)`：3.1.6.6 的签名只带 `session_id`，拿不到待校验的提问文本，因此
        // 无法回填 `question`；调用方在签名确认前不得据此拒绝请求（空问题仍由端点/业务层判定）。
        BtwCallContext::default()
    }

    fn run_side_question<'a>(
        &'a self,
        session_id: &'a SessionId,
        question: &'a str,
        request: &'a RequestContext,
    ) -> BoxFuture<'a, Result<BtwReply, BtwError>> {
        Box::pin(async move {
            let Some(question) = prepare_question(question) else {
                return Err(BtwError::NoResponse);
            };
            if let Some(reply) = self.cached_reply(session_id, question) {
                return Ok(reply);
            }
            let reply = self.answer(session_id, question, request).await?;
            self.cache_reply(session_id, question, &reply);
            Ok(reply)
        })
    }
}

/// 分发阶段的失败：区分「没发出去」与「上游终态失败」，两者都映射成 `BtwError::Api`，
/// 但取消与畸形流另有判别。
enum DispatchFailure {
    /// 运行时未就绪、绑定或准备失败、超时：携带可透出的原因。
    Unavailable(String),
    /// 上游终态失败。`CallFailure` 体积较大，装箱避免撑大所有返回类型。
    Model(Box<CallFailure>),
    /// 取消：不计失败也不要文案。
    Cancelled,
    /// 流没有给出终态：按无回复处理。
    NoTerminal,
}

impl DispatchFailure {
    /// 分发失败 → 契约错误。
    ///
    /// 只透出公开错误投影（`to_public_error`）：上游原文、提示词与响应正文都不进错误链。
    fn into_btw_error(self) -> BtwError {
        match self {
            Self::Unavailable(reason) => BtwError::Api(format!("(API error: {reason})")),
            Self::Model(failure) => BtwError::Api(format!(
                "(API error: {})",
                failure.to_public_error().message
            )),
            Self::Cancelled => BtwError::Api("(API error: side question was aborted)".to_owned()),
            Self::NoTerminal => BtwError::NoResponse,
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_btw/tests.rs"]
mod tests;
