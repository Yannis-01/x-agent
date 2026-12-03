//! compact-llm：CompactEngine 插槽实现。
//!
//! 引擎只经 compact 的 `CompactEngine` 插槽调度：读取同一修订的请求快照、按全量/部分
//! 方向选择摘要段、构建压缩提示词并调用模型生成摘要。提交压缩边界、校验与事件发布归
//! compact 主流程，本模块不直接改写会话。
//!
//! TODO(design): 设计中的 fork 子 agent 摘要路径依赖 subagent 插件（尚未实现）；当前
//! 使用模型运行时直连的流式回退路径。subagent 落地后在此替换并保留同一 `SummaryClient`
//! 边界，使引擎主体与测试不受影响。
//! TODO(design): 压缩后关键内容恢复、附件重声明与会话 start hooks 依赖 fs / 附件服务，
//! 当前只保证摘要正文生成；compact 主流程提交边界后由后续插件补齐恢复链。
//! TODO(design): pass 2 近期交互轨迹（第 12 节）尚未接入，当前只产 pass 1 的 1-11 节。

use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::context_management::BoxFuture;
use context_management_contracts::context_management::session_management::compact::{
    CompactDirection, CompactEngine, CompactError, CompactStrategy, CompactTrigger,
};
use context_management_contracts::context_management::session_management::context::RequestContext;
use context_management_contracts::context_management::session_management::session::{
    Message, MessageId,
};
use context_management_contracts::model_management::model_access::ModelId;
use context_management_contracts::services::session_management::context::ContextTokenMeterService;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelRef,
    RequestId, SubjectId, TraceId,
};
use model_access_contracts::services::LlmRuntime;
use uuid::Uuid;

use super::prompt;
use super::prompt::RecoveryPhase;
#[cfg(test)]
use super::timing::CompactTimingRecord;
use super::timing::{CompactTiming, CompactTimingHandle};

const LOG_TARGET: &str = "codeagent_compact_llm";
/// 摘要请求的最大输出 token（设计 `ARGS_MAX_OUTPUT_TOKENS_FOR_SUMMARY` 默认 20000）。
const SUMMARY_MAX_OUTPUT_TOKENS: u64 = 20_000;
/// 单次摘要模型调用的最长等待时间。
const SUMMARY_MODEL_TIMEOUT: Duration = Duration::from_secs(300);
/// 模型把错误文案当作正文返回时的前缀（与 API 错误文案约定一致）。
const API_ERROR_PREFIX: &str = "API Error";

/// 摘要生成端口：生产实现走模型运行时，测试可注入确定性假件。
pub(crate) trait SummaryClient: Send + Sync {
    fn summarize<'a>(
        &'a self,
        session_id: &'a core_contracts::SessionId,
        model: &'a ModelId,
        system_prompt: &'a str,
        transcript: &'a str,
    ) -> BoxFuture<'a, Result<String, CompactError>>;
}

/// 摘要引擎：持有模型客户端与进程级计时缓冲。
pub struct CompactLlm {
    client: Arc<dyn SummaryClient>,
    timing: Arc<CompactTiming>,
}

impl CompactLlm {
    /// 由当前 Cordis 代次构造引擎；模型运行时在调用时按需解析。
    pub fn new(run: PluginRunContext) -> Self {
        Self::with_parts(
            Arc::new(RuntimeSummaryClient { run }),
            Arc::new(CompactTiming::default()),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_client(client: Arc<dyn SummaryClient>) -> Self {
        Self::with_parts(client, Arc::new(CompactTiming::default()))
    }

    fn with_parts(client: Arc<dyn SummaryClient>, timing: Arc<CompactTiming>) -> Self {
        Self { client, timing }
    }

    #[cfg(test)]
    pub(crate) fn recent_timing_records(&self) -> Vec<CompactTimingRecord> {
        self.timing.recent_records()
    }

    async fn summarize_once(
        &self,
        session_id: &core_contracts::SessionId,
        model: &ModelId,
        system_prompt: &str,
        transcript: &str,
    ) -> Result<String, CompactError> {
        match self
            .client
            .summarize(session_id, model, system_prompt, transcript)
            .await
        {
            Ok(raw) => validate_summary(&raw),
            Err(error) => Err(error),
        }
    }
}

/// 一次压缩所需的提示词快照；`From` 方向保留全量消息与待摘要段标记。
struct PromptPlan {
    messages: Vec<Message>,
    marker: Option<usize>,
    direction: Option<CompactDirection>,
    instructions: Option<String>,
    summary_instructions: String,
    transcript: String,
    strategy: CompactStrategy,
}

impl PromptPlan {
    fn build(
        request: &RequestContext,
        instructions: Option<String>,
        direction: Option<CompactDirection>,
        message_id: Option<MessageId>,
    ) -> Result<Self, CompactError> {
        let (summarized, kept) =
            prompt::select_messages(&request.messages, direction, message_id.as_ref())?;
        if summarized.len() < 2 {
            return Err(CompactError::NotEnoughMessages);
        }
        // From 方向按设计发送全量消息（缓存前缀策略），但只摘要 pivot 之后的段。
        let (messages, marker) = if direction == Some(CompactDirection::From) {
            (request.messages.clone(), Some(kept.len()))
        } else {
            (summarized, None)
        };
        let (summary_instructions, transcript) = prompt::build_messages_with_marker(
            &request.system_prompt,
            &messages,
            marker,
            instructions.as_deref(),
            direction,
        );
        let strategy = if direction.is_some() {
            CompactStrategy::Partial
        } else {
            CompactStrategy::Auto
        };
        Ok(Self {
            messages,
            marker,
            direction,
            instructions,
            summary_instructions,
            transcript,
            strategy,
        })
    }
}

impl CompactLlm {
    /// 执行一次摘要并按 PTL 两阶段恢复；返回最终结果和最后一次尝试的耗时。
    async fn generate_with_recovery(
        &self,
        session_id: &core_contracts::SessionId,
        model: &ModelId,
        system_prompt: &[String],
        plan: &PromptPlan,
        handle: &mut CompactTimingHandle,
    ) -> (Result<String, CompactError>, u64) {
        let mut summary_instructions = plan.summary_instructions.clone();
        let mut transcript = plan.transcript.clone();
        let mut attempt_started = Instant::now();
        let mut outcome = self
            .summarize_once(session_id, model, &summary_instructions, &transcript)
            .await;
        for phase in [
            RecoveryPhase::TrimToolResults,
            RecoveryPhase::DropCurrentTurn,
        ] {
            if !matches!(outcome, Err(CompactError::PromptTooLong)) {
                break;
            }
            let Some((next_instructions, next_transcript)) = prompt::build_recovery_messages(
                system_prompt,
                &plan.messages,
                plan.marker,
                plan.instructions.as_deref(),
                plan.direction,
                phase,
            ) else {
                break;
            };
            self.timing.record_step(
                handle,
                recovery_step_name(phase),
                attempt_started.elapsed().as_millis() as u64,
                true,
            );
            summary_instructions = next_instructions;
            transcript = next_transcript;
            attempt_started = Instant::now();
            outcome = self
                .summarize_once(session_id, model, &summary_instructions, &transcript)
                .await;
        }
        (outcome, attempt_started.elapsed().as_millis() as u64)
    }
}

impl CompactEngine for CompactLlm {
    fn compact<'a>(
        &'a self,
        session_id: &'a core_contracts::SessionId,
        request: &'a RequestContext,
        instructions: Option<String>,
        direction: Option<CompactDirection>,
        message_id: Option<MessageId>,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        Box::pin(async move {
            let plan = PromptPlan::build(request, instructions, direction, message_id)?;
            // 引擎不知道触发来源（契约只传方向）；计时维度按手动入口记录，仅作诊断。
            let mut handle = self.timing.start(plan.strategy, CompactTrigger::Manual);
            let (outcome, elapsed) = self
                .generate_with_recovery(
                    session_id,
                    &request.model,
                    &request.system_prompt,
                    &plan,
                    &mut handle,
                )
                .await;
            self.timing
                .record_step(&mut handle, "llm_summary", elapsed, outcome.is_ok());
            self.timing.end(handle);
            log_summary(session_id, &outcome);
            outcome
        })
    }
}

fn recovery_step_name(phase: RecoveryPhase) -> &'static str {
    match phase {
        RecoveryPhase::TrimToolResults => "ptl_recovery_trim_tool_results",
        RecoveryPhase::DropCurrentTurn => "ptl_recovery_drop_current_turn",
    }
}

fn log_summary(session_id: &core_contracts::SessionId, outcome: &Result<String, CompactError>) {
    match outcome {
        Ok(summary) => tracing::info!(
            target: LOG_TARGET,
            session_id = %session_id,
            summary_chars = summary.chars().count(),
            "compact_llm_summary_generated"
        ),
        Err(error) => tracing::warn!(
            target: LOG_TARGET,
            session_id = %session_id,
            error = ?error,
            "compact_llm_summary_failed"
        ),
    }
}

/// 摘要正文校验：空正文或模型把 API 错误文案当正文返回都按引擎失败处理。
fn validate_summary(raw: &str) -> Result<String, CompactError> {
    let summary = prompt::extract_raw_summary(raw);
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(CompactError::Engine(
            "Failed to generate conversation summary - response did not contain valid text content"
                .to_owned(),
        ));
    }
    if summary.starts_with(API_ERROR_PREFIX)
        || summary.starts_with(&format!("Please run /login · {API_ERROR_PREFIX}"))
    {
        // 不把模型返回的错误文案带进日志/错误链，避免泄露模型响应正文。
        return Err(CompactError::Engine(
            "summary model returned an API error".to_owned(),
        ));
    }
    Ok(summary.to_owned())
}

/// 模型运行时摘要客户端：解析会话模型路由并发出一次纯文本请求。
struct RuntimeSummaryClient {
    run: PluginRunContext,
}

impl SummaryClient for RuntimeSummaryClient {
    fn summarize<'a>(
        &'a self,
        session_id: &'a core_contracts::SessionId,
        model: &'a ModelId,
        system_prompt: &'a str,
        transcript: &'a str,
    ) -> BoxFuture<'a, Result<String, CompactError>> {
        let run = self.run.clone();
        let session_id = session_id.clone();
        let model = model.clone();
        let system_prompt = system_prompt.to_owned();
        let transcript = transcript.to_owned();
        Box::pin(async move {
            let runtime = run.lookup_service::<LlmRuntime>().map_err(|error| {
                CompactError::Engine(format!("model runtime unavailable: {error:?}"))
            })?;
            let model_ref = resolve_model(&runtime, &model)?;
            ensure_prompt_fits(&run, &session_id, &model, &system_prompt, &transcript)?;
            let mut call = runtime.prepare_call(&model_ref).map_err(|error| {
                CompactError::Engine(format!("model call unavailable: {error:?}"))
            })?;
            let messages = vec![
                KernelMessage::System(system_prompt),
                KernelMessage::User(transcript),
            ];
            let deadline = Instant::now() + SUMMARY_MODEL_TIMEOUT;
            let mut context = CallContext::new(
                RequestId::new(Uuid::new_v4().to_string()),
                TraceId::new(Uuid::new_v4().to_string()),
                deadline,
                SubjectId::new("compact-llm"),
            );
            context.session_id = Some(session_id.clone());
            let request = KernelModelRequest {
                messages: &messages,
                remaining_tokens: SUMMARY_MAX_OUTPUT_TOKENS,
                // 内部摘要调用不消耗用户轮次预算；显式标记为不设成本上限。
                remaining_cost_micros: u64::MAX,
            };
            let reply = call.complete(request, context).await.map_err(|failure| {
                match failure.category {
                    // 契约没有独立的 prompt-too-long 类别：资源耗尽按 PTL 交给两阶段恢复。
                    ErrorCategory::ResourceExhausted => CompactError::PromptTooLong,
                    category => {
                        CompactError::Engine(format!("summary model call failed: {category:?}"))
                    }
                }
            })?;
            match reply.action {
                ModelAction::Final(text) => Ok(text),
                ModelAction::TextTool(call) => Err(CompactError::Engine(format!(
                    "summary model requested a tool instead of text: {}",
                    call.call_id
                ))),
            }
        })
    }
}

/// 调用前用 token 计量预检提示词是否超出模型输入窗口；计量服务缺失时跳过。
fn ensure_prompt_fits(
    run: &PluginRunContext,
    session_id: &core_contracts::SessionId,
    model: &ModelId,
    system_prompt: &str,
    transcript: &str,
) -> Result<(), CompactError> {
    let Ok(meter) = run.lookup_service::<ContextTokenMeterService>() else {
        return Ok(());
    };
    let Ok(tokens) = meter
        .api
        .estimate_text(&format!("{system_prompt}\n{transcript}"), model)
    else {
        return Ok(());
    };
    let Ok(limits) = meter
        .api
        .get_effective_context_window_size(session_id, model)
    else {
        return Ok(());
    };
    let budget = if limits.max_input > 0 {
        limits.max_input
    } else {
        limits.context_window
    };
    if budget > 0 && tokens >= budget {
        return Err(CompactError::PromptTooLong);
    }
    Ok(())
}

/// 解析模型路由：按模型 ID 匹配已注册 provider，兼容 `provider/model` 形态。
fn resolve_model(runtime: &LlmRuntime, model: &ModelId) -> Result<ModelRef, CompactError> {
    if let Some((provider_id, model_id)) = model.0.split_once('/')
        && runtime.providers().iter().any(|provider| {
            provider.id == provider_id && provider.models.iter().any(|id| id == model_id)
        })
    {
        return Ok(ModelRef {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        });
    }
    for provider in runtime.providers() {
        if provider.models.iter().any(|model_id| model_id == &model.0) {
            return Ok(ModelRef {
                provider_id: provider.id,
                model_id: model.0.clone(),
            });
        }
    }
    Err(CompactError::Engine(format!(
        "model {} is not registered",
        model.0
    )))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_llm/tests.rs"]
mod tests;
