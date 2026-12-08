//! 模型服务查询：窗口能力与会话当前模型。
//!
//! 都用 cordis 的**根访问视图**（`Context::root()`，`access == None`）在调用时解析：
//! 根视图不校验声明与 apply 代次，因此可以长期持有、跨 apply 代次复用；
//! 而 `PluginRunContext` 绑定单次 apply 代次，重启后解析会返回 `InactiveContext`。
//!
//! 服务未发布或模型未登记时统一返回 `None`，由调用方回退（窗口回退模型族规则表等）。

use std::time::{Duration, Instant};

use context_management_contracts::context::context_token_meter::ContextWindowLimits;
use context_management_contracts::context::service::ContextTokenMeterService;
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_contracts::{
    CallContext, ModelCapabilities, ModelRef, RequestId, SessionId, SubjectId, TraceId,
};
use model_access_contracts::LlmRuntimeService;
use model_access_contracts::ModelSelectionBackend;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;
use uuid::Uuid;

use agent_runtime_contracts::TurnAdmissionScope;

/// 向模型服务查询窗口的等待上限：只是读取能力快照，超时按查询失败回退。
const WINDOW_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// 窗口解析留痕的日志目标：宿主可按它把窗口来源放进本机诊断输出。
pub const WINDOW_LOG_TARGET: &str = "codeagent_context_window";
/// 未声明输出上限时的封顶规则：窗口的四分之一，且不超过该绝对上界。
const MAX_OUTPUT_RATIO: u64 = 4;
const MAX_OUTPUT_CAP: u64 = 32_000;

/// 本次请求的窗口上限：先向模型服务查询本轮绑定路由的窗口，查询不到再回退 token 计量服务。
///
/// 模型服务是窗口的唯一权威来源：它的 `model_context_window` 读的是本轮实际绑定目标的能力
/// 快照。只有模型服务缺席、绑定失败或模型没有声明窗口时才回退，回到计量服务的声明/族规则
/// 兜底，并保留它在日志里的来源标记。
pub(crate) async fn window_limits(
    run: &PluginRunContext,
    session_id: &SessionId,
    model: &ModelRef,
) -> ContextWindowLimits {
    if let Some(limits) = bound_window(run, session_id).await {
        tracing::debug!(
            target: WINDOW_LOG_TARGET,
            session_id = %session_id,
            model = %model.model_id,
            source = "model",
            context_window = limits.context_window,
            max_input = limits.max_input,
            max_output = limits.max_output,
            "context_window_resolved"
        );
        return limits;
    }
    let limits = meter_limits(run, session_id, model).unwrap_or(ContextWindowLimits {
        context_window: 0,
        max_input: 0,
        max_output: 0,
    });
    tracing::debug!(
        target: WINDOW_LOG_TARGET,
        session_id = %session_id,
        model = %model.model_id,
        source = "meter",
        context_window = limits.context_window,
        max_input = limits.max_input,
        max_output = limits.max_output,
        "context_window_resolved"
    );
    limits
}

/// 模型服务给出的窗口：绑定本轮运行时后读取 `model_context_window`。
async fn bound_window(
    run: &PluginRunContext,
    session_id: &SessionId,
) -> Option<ContextWindowLimits> {
    let service = match run.get::<LlmRuntimeService>() {
        Ok(service) => service,
        Err(error) => {
            tracing::debug!(
                target: WINDOW_LOG_TARGET,
                session_id = %session_id,
                reason = "lookup",
                error = ?error,
                "context_window_model_unavailable"
            );
            return None;
        }
    };
    let context = model_call_context(session_id);
    service
        .call_async(|service, _| async move {
            let api = match service.bind(context, None) {
                Ok(api) => api,
                Err(error) => {
                    tracing::debug!(
                        target: WINDOW_LOG_TARGET,
                        session_id = %session_id,
                        reason = "bind",
                        error = ?error,
                        "context_window_model_unavailable"
                    );
                    return None;
                }
            };
            let window = match api.model_context_window(None).await {
                Ok(window) => window,
                Err(error) => {
                    tracing::debug!(
                        target: WINDOW_LOG_TARGET,
                        session_id = %session_id,
                        reason = "query",
                        error = ?error,
                        "context_window_model_unavailable"
                    );
                    return None;
                }
            };
            let context_window = u64::from(window.context_window);
            Some(ContextWindowLimits {
                context_window,
                max_input: window
                    .max_input_tokens
                    .map(u64::from)
                    .unwrap_or(context_window),
                max_output: window
                    .max_output_tokens
                    .map(u64::from)
                    .unwrap_or((context_window / MAX_OUTPUT_RATIO).min(MAX_OUTPUT_CAP)),
            })
        })
        .await
        .ok()
        .flatten()
}

/// 计量服务的窗口：它自己按「模型能力声明 → 模型族规则表 → 默认保守窗口」解析。
fn meter_limits(
    run: &PluginRunContext,
    session_id: &SessionId,
    model: &ModelRef,
) -> Option<ContextWindowLimits> {
    let meter = run.service_snapshot::<ContextTokenMeterService>().ok()?;
    meter
        .api
        .get_effective_context_window_size(session_id, model)
        .ok()
}

/// 窗口查询的调用上下文：只读能力快照，不会准备或分发一次推理。
fn model_call_context(session_id: &SessionId) -> CallContext {
    let request_id = Uuid::new_v4().to_string();
    let mut context = CallContext::new(
        RequestId::new(request_id.clone()),
        TraceId::new(request_id),
        Instant::now() + WINDOW_QUERY_TIMEOUT,
        SubjectId::new("context-window"),
    );
    context.session_id = Some(session_id.clone());
    context
}

/// 该模型声明的能力（窗口、输入/输出上限）；目录未发布或未声明时返回 `None`。
pub(crate) fn capabilities(root: &Context, model: &ModelRef) -> Option<ModelCapabilities> {
    let catalog = root.get::<LlmRuntime>().ok()?;
    catalog
        .call(|catalog, _| catalog.model_capabilities_for(None, model))
        .ok()
        .flatten()
}

/// 会话当前使用的模型；选择器未发布、会话无绑定或查询失败时返回 `None`。
pub(crate) fn session_model(root: &Context, session_id: &str) -> Option<ModelRef> {
    let selector = root.get::<ModelSelector>().ok()?;
    selector
        .call(|selector, _| selector.current(session_id, TurnAdmissionScope::Launcher))
        .ok()?
        .ok()
        .map(|choice| choice.model)
}
