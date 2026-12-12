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
use model_access_contracts::inference::ModelTargetOptions;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::TranscriptModelSelection;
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
    // 调用方还没有解析出模型时（空的模型引用），窗口按会话当前模型解析。
    let session_model = if model.model_id.is_empty() {
        session_model_or_transcript(&run.context().root(), session_id).await
    } else {
        None
    };
    let model = session_model.as_ref().unwrap_or(model);
    if let Some(limits) = bound_window(run, session_id, model).await {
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
///
/// 先让模型服务按会话解析本轮模型；会话对模型选择器不可见时（例如按启动器范围查询其他主体
/// 创建的会话），再按会话模型显式查询目录里声明的窗口。
async fn bound_window(
    run: &PluginRunContext,
    session_id: &SessionId,
    model: &ModelRef,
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
    let mut context = model_call_context(session_id);
    let routes =
        core_runtime_services::llm::SessionModelRoutes::resolve(run.context(), &mut context)
            .ok()?;
    let target = (!model.model_id.is_empty()).then(|| ModelTargetOptions {
        model_id: Some(model.model_id.clone()),
        route: model
            .provider_id
            .clone()
            .filter(|provider_id| !provider_id.is_empty()),
    });
    service
        .call_async(|service, _| async move {
            let api = match service.bind(context, routes.as_ref()) {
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
                Err(_) => {
                    let target = target?;
                    match api.model_context_window(Some(target)).await {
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
                    }
                }
            };
            Some(limits_of(window))
        })
        .await
        .ok()
        .flatten()
}

/// 模型服务声明的三档上限；未声明输出上限时按窗口的四分之一封顶。
fn limits_of(window: model_access_contracts::inference::ModelContextWindow) -> ContextWindowLimits {
    let context_window = u64::from(window.context_window);
    ContextWindowLimits {
        context_window,
        max_input: window
            .max_input_tokens
            .map(u64::from)
            .unwrap_or(context_window),
        max_output: window
            .max_output_tokens
            .map(u64::from)
            .unwrap_or((context_window / MAX_OUTPUT_RATIO).min(MAX_OUTPUT_CAP)),
    }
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

/// 会话当前使用的模型：先问模型选择器；会话对选择器不可见时（例如服务重启后尚未加载的
/// 会话），读会话转录里保存的模型；两者都没有时用会话开新一轮时会采用的初始模型，与会话
/// 模型接口对这类会话的口径一致。只有连初始模型都解析不到时才返回 `None`，由调用方回退。
pub(crate) async fn session_model_or_transcript(
    root: &Context,
    session_id: &SessionId,
) -> Option<ModelRef> {
    if let Some(model) = session_model(root, session_id.as_str()) {
        return Some(model);
    }
    if let Ok(reader) = root.get::<TranscriptModelSelection>() {
        let id = session_id.clone();
        let stored = reader
            .call_async(|reader, _| async move { reader.0.get(&id).await })
            .await
            .ok()
            .and_then(|stored| stored.ok().flatten());
        if stored.is_some() {
            return stored;
        }
    }
    // 从未显式选模的会话不会在转录里保存模型：它每一轮用的就是初始模型。
    initial_model(root)
}

/// 会话开新一轮时会采用的模型：模型选择器按启动器范围给出的初始模型（用户默认，其次是
/// 部署默认）。选择器未发布或没有可用默认模型时返回 `None`。
fn initial_model(root: &Context) -> Option<ModelRef> {
    let selector = root.get::<ModelSelector>().ok()?;
    selector
        .call(|selector, _| selector.initial_model(TurnAdmissionScope::Launcher))
        .ok()?
        .ok()
}
