//! 请求作用域内的模型推理。认证后的调用上下文由宿主提供。

use agent_model_inference_support::observation::Truncation;
use agent_model_inference_support::{CONTEXT_ATTACHMENT_BLOCK, context_attachment_text};
use agent_runtime_contracts::TurnAdmissionScope;
use cac_llm_contracts::request_log::{AttemptEvent, RequestInfo, observe_attempt};
use cac_llm_contracts::services::RequestLog;
use cordis_plugin_sdk::ServiceRef;
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, KernelMessage, KernelModelRequest, Modality,
    ModelAction, ModelAdapter as _, ModelCapabilities, ModelChunk, ModelContentBlock, ModelFailure,
    ModelFailureDetail, ModelRef, ModelRouteScope, TextToolCall, TextToolFeedback,
};
use core_runtime_services::llm::SessionModelFallback;
use futures_util::StreamExt;
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionError,
    inference::{
        AdapterCall, BlockHeader, CallControls, CallFailure, CallPurpose, Chunk, ChunkStream,
        CodecHandle, ContentBlock, CoreError, LlmRuntimeApi, MessageContent, ModelContextWindow,
        ModelInfo, ModelReply, ModelTargetOptions, PROTOCOL_PROFILE_UNREGISTERED,
        PrepareCallOptions, PreparedCall, ProtocolCodec, ProtocolProfile, RetryHint, Role,
        RuntimeFuture, StopReason, ThinkingConfig, ToolChoice, TransportPreference,
    },
    services::{BoundModelRoute as BoundRoute, LlmRuntime, ModelProviderService},
};
use model_providers_contracts::model_defaults::{
    ModelCallDefaults, RequestOverrides, ResolvedCallDefaults,
};
use model_selection_contracts::{
    SessionModelRequest, TranscriptModelSelector, services::ModelSelector,
};
use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    HttpsCodecRegistry,
    agent_model_config::{AgentModelConfig, AgentModelConfigs},
};

#[cfg(test)]
#[path = "../tests/unit/inference.rs"]
mod tests;

const MODEL_UNAVAILABLE: CoreError = CoreError::Unavailable {
    code: "MODEL_UNAVAILABLE",
};

/// The host supplies the codec registry shared with the outbound adapters.
#[derive(Clone, Copy)]
pub struct CodecRegistry {
    pub contains: fn(&str) -> bool,
    pub register: fn(ProtocolProfile, Arc<dyn ProtocolCodec>) -> Result<CodecHandle, CoreError>,
}

impl CodecRegistry {
    /// Uses the same protocol registry as the built-in HTTPS gateways.
    pub fn https_builtins() -> Self {
        Self {
            contains: |profile| HttpsCodecRegistry::builtins().contains(profile),
            register: |profile, codec| {
                HttpsCodecRegistry::builtins().register_native(profile, codec)
            },
        }
    }
}

type StreamObserver =
    for<'a> fn(core_contracts::ModelChunkStream<'a>) -> core_contracts::ModelChunkStream<'a>;

#[derive(Clone, Copy)]
struct TurnBudget {
    /// 本次模型调用可用的剩余输出 token 预算。
    tokens: u64,
    /// 已绑定接入可用的剩余费用预算，以计费单位的百万分之一计。
    cost_micros: u64,
    observe: Option<StreamObserver>,
}

fn kernel_tool(
    id: String,
    name: &str,
    input: &serde_json::Value,
) -> Result<TextToolCall, ErrorCategory> {
    use tool_execution_contracts::services::{TEXT_OPERATIONS, text_tool_name};
    let operation = TEXT_OPERATIONS
        .iter()
        .copied()
        .find(|op| text_tool_name(*op) == name)
        .ok_or(ErrorCategory::Validation)?;
    let text = input
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("text"))
        .and_then(serde_json::Value::as_str)
        .ok_or(ErrorCategory::Validation)?;
    Ok(TextToolCall {
        call_id: id,
        operation,
        text: text.into(),
    })
}

/// 按宿主提供的调用主体、模型可见范围和截止时间执行推理。
pub struct ScopedModelRuntime<'a> {
    request_log: Option<ServiceRef<RequestLog>>,
    events: Option<crate::model_events::ModelNotifications>,
    source: RouteSource<'a>,
    context: CallContext,
    codecs: CodecRegistry,
}

enum RouteSource<'a> {
    Catalog(CatalogScope<'a>),
    Turn {
        provider: &'a ModelProviderService,
        budget: TurnBudget,
    },
}

/// A dedicated host can bind one fixed model without a selection store.
/// Losing a dynamic selector must never turn into a global default.
#[derive(Clone, Copy)]
pub(crate) enum SessionDefault {
    RequireSelection,
    FixedCatalog,
}

#[derive(Clone)]
struct CatalogScope<'a> {
    session_default: SessionDefault,
    agent_models: Option<&'a AgentModelConfigs>,
    catalog: &'a LlmRuntime,
    selector: Option<CatalogSelector<'a>>,
    routes: Option<&'a ModelRouteScope>,
    session_models: Option<&'a ServiceRef<TranscriptModelSelector>>,
    call_defaults: Option<ServiceRef<ModelCallDefaults>>,
    /// A kernel-admitted model binding bypasses session/default selection.
    fixed_target: Option<ModelTargetOptions>,
}

#[derive(Clone)]
enum CatalogSelector<'a> {
    Borrowed(&'a dyn ModelSelectionBackend),
    Service(ServiceRef<ModelSelector>),
}

impl CatalogSelector<'_> {
    fn call<T>(
        &self,
        read: impl FnOnce(&dyn ModelSelectionBackend) -> Result<T, ModelSelectionError>,
    ) -> Result<T, ModelSelectionError> {
        match self {
            Self::Borrowed(selector) => read(*selector),
            Self::Service(selector) => selector
                .call(|selector, _| read(selector))
                .map_err(|_| ModelSelectionError::Unavailable)?,
        }
    }
}

impl<'a> ScopedModelRuntime<'a> {
    /// 为已授权的目录调用方创建运行时句柄。`selector` 可提供会话或用户的默认模型，
    /// `routes` 可提供工作区的模型可见范围。
    pub fn for_catalog(
        catalog: &'a LlmRuntime,
        selector: Option<&'a dyn ModelSelectionBackend>,
        routes: Option<&'a ModelRouteScope>,
        context: CallContext,
        codecs: CodecRegistry,
    ) -> Self {
        Self::for_catalog_with_session_models(
            catalog,
            selector,
            routes,
            context,
            codecs,
            None,
            SessionDefault::RequireSelection,
        )
    }

    pub(crate) fn for_catalog_with_session_models(
        catalog: &'a LlmRuntime,
        selector: Option<&'a dyn ModelSelectionBackend>,
        routes: Option<&'a ModelRouteScope>,
        context: CallContext,
        codecs: CodecRegistry,
        session_models: Option<&'a ServiceRef<TranscriptModelSelector>>,
        session_default: SessionDefault,
    ) -> Self {
        Self {
            request_log: None,
            events: None,
            source: RouteSource::Catalog(CatalogScope {
                session_default,
                agent_models: None,
                catalog,
                selector: selector.map(CatalogSelector::Borrowed),
                routes,
                session_models,
                call_defaults: None,
                fixed_target: None,
            }),
            context,
            codecs,
        }
    }

    pub(crate) fn with_agent_models(mut self, configs: &'a AgentModelConfigs) -> Self {
        if let RouteSource::Catalog(scope) = &mut self.source {
            scope.agent_models = Some(configs);
        }
        self
    }

    /// Resolve model selection through the published plugin service.
    pub fn with_model_selector(mut self, selector: Option<ServiceRef<ModelSelector>>) -> Self {
        if let RouteSource::Catalog(scope) = &mut self.source {
            scope.selector = selector.map(CatalogSelector::Service);
        }
        self
    }

    /// Attach the optional host service that owns per-session request recording.
    pub fn with_request_log(mut self, request_log: Option<ServiceRef<RequestLog>>) -> Self {
        self.request_log = request_log;
        self
    }

    pub(crate) fn with_events(mut self, events: crate::model_events::ModelNotifications) -> Self {
        self.events = Some(events.for_session(self.context.session_id.as_ref()));
        self
    }

    /// Provide the database-backed defaults port for catalog-based calls.
    pub fn with_call_defaults(mut self, defaults: Option<ServiceRef<ModelCallDefaults>>) -> Self {
        if let RouteSource::Catalog(scope) = &mut self.source {
            scope.call_defaults = defaults;
        }
        self
    }

    /// Pin the model selected by the kernel RunBinding for this runtime handle.
    /// This keeps kernel execution independent from mutable session/default selection.
    pub(crate) fn with_fixed_target(mut self, target: ModelTargetOptions) -> Self {
        if let RouteSource::Catalog(scope) = &mut self.source {
            scope.fixed_target = Some(target);
        }
        self
    }

    /// Create a handle for the Provider and budget already admitted by the host.
    pub fn for_turn(
        provider: &'a ModelProviderService,
        request: &KernelModelRequest<'_>,
        context: CallContext,
        codecs: CodecRegistry,
        observe: Option<StreamObserver>,
    ) -> Self {
        Self {
            request_log: None,
            events: None,
            source: RouteSource::Turn {
                provider,
                budget: TurnBudget {
                    tokens: request.remaining_tokens,
                    cost_micros: request.remaining_cost_micros,
                    observe,
                },
            },
            context,
            codecs,
        }
    }
}

impl CatalogScope<'_> {
    // A transcript can have a trusted local project before a durable binding exists.
    // Never override a workspace or switch the authenticated owner.
    async fn local_project(
        &self,
        context: &CallContext,
    ) -> Result<Option<ModelRouteScope>, CoreError> {
        use core_runtime_services::http_server::RequestPrincipal;
        match (
            core_runtime_services::llm::model_route_principal(),
            self.routes,
        ) {
            (Some(RequestPrincipal::Launcher), None) => {}
            (Some(RequestPrincipal::Device { owner_id }), Some(route))
                if route.workspace_id.is_none() && route.owner_id == owner_id => {}
            _ => return Ok(None),
        }
        let (Some(store), Some(id)) = (self.session_models, context.session_id.clone()) else {
            return Ok(None);
        };
        let routes = self.routes.cloned();
        let project = store
            .call_async(move |store, _| async move { store.0.session_project(&id, routes).await })
            .await
            .map_err(|_| MODEL_UNAVAILABLE)?
            .map_err(|_| MODEL_UNAVAILABLE)?;
        if let (Some(owner), Some(project)) = (self.routes, &project)
            && owner.owner_id != project.owner_id
        {
            return Err(CoreError::PermissionDenied);
        }
        Ok(project)
    }

    fn with_project<'a>(&'a self, project: &'a Option<ModelRouteScope>) -> CatalogScope<'a> {
        CatalogScope {
            routes: project.as_ref().or(self.routes),
            ..self.clone()
        }
    }

    fn agent_config(&self, context: &CallContext) -> AgentModelConfig {
        self.agent_models
            .and_then(|store| store.for_call(context))
            .unwrap_or_default()
    }

    fn notify_missing(
        &self,
        events: Option<&crate::model_events::ModelNotifications>,
        context: &CallContext,
        model: Option<&ModelRef>,
    ) {
        use model_providers_contracts::events::PermissionLossReason;
        let (Some(events), Some(session)) = (events, context.session_id.as_ref()) else {
            return;
        };
        let providers = match self.routes {
            Some(routes) => self.catalog.providers_for(routes),
            None => self.catalog.providers(),
        };
        // An empty first launch or an unconfigured provider is not a fetch failure.
        let has_routes = providers.iter().any(|provider| !provider.models.is_empty());
        if has_routes {
            events.catalog_available(session);
        }
        if !has_routes
            && let Some(defaults) = &self.call_defaults
            && defaults
                .call(|reader, _| reader.0.catalog_fetch_failed(self.routes))
                .unwrap_or(false)
        {
            events.empty(session);
        } else if let Some(model) = model {
            events.lost(session, model, PermissionLossReason::ModelNotInCatalog);
        }
    }

    /// 在可见目录中解析指定模型，或按 `context` 解析默认模型。
    /// 仅提供模型 ID 时取按接入 ID 排序的首条可用路由。仅提供接入时须与默认模型的接入一致。
    async fn target(
        &self,
        target: Option<ModelTargetOptions>,
        context: &CallContext,
    ) -> Result<ModelRef, CoreError> {
        let target = self.fixed_target.clone().or(target).unwrap_or_default();
        if target
            .model_id
            .as_ref()
            .is_some_and(|id| id.trim().is_empty())
            || target
                .route
                .as_ref()
                .is_some_and(|route| route.trim().is_empty())
        {
            return Err(CoreError::InvalidConfig);
        }
        if let Some(model_id) = target.model_id {
            if let Some(provider_id) = target.route {
                return Ok(ModelRef {
                    provider_id: Some(provider_id),
                    model_id,
                });
            }
            return crate::resolve_model_reference(
                self.catalog,
                self.routes,
                ModelRef {
                    provider_id: None,
                    model_id,
                },
            )
            .ok_or(MODEL_UNAVAILABLE);
        }
        let admission = self.routes.map_or(TurnAdmissionScope::Launcher, |scope| {
            TurnAdmissionScope::Owner(&scope.owner_id)
        });
        let model = match (self.selector.as_ref(), &context.session_id) {
            (Some(selector), Some(session)) => {
                let agent = SessionModelFallback::for_call(context);
                if let Some(store) = self.session_models {
                    // 显式指定的本次 Agent 模型不改变会话选择。
                    if target.route.is_none()
                        && let Some(SessionModelFallback::Selected(model)) = agent
                    {
                        model
                    } else {
                        let id = session.clone();
                        let routes = self.routes.cloned();
                        store
                            .call_async(move |service, _| async move {
                                service
                                    .0
                                    .select(&id, routes, SessionModelRequest::Read)
                                    .await
                            })
                            .await
                            .map_err(|_| MODEL_UNAVAILABLE)?
                            .map_err(|_| MODEL_UNAVAILABLE)?
                    }
                } else {
                    // 独立注入的推理后端可以不发布会话服务。
                    match selector.call(|selector| selector.current(session.as_str(), admission)) {
                        Ok(choice) => choice.model,
                        Err(ModelSelectionError::SessionNotFound) if target.route.is_none() => {
                            match agent {
                                Some(SessionModelFallback::Selected(model)) => model,
                                Some(SessionModelFallback::Initial) => selector
                                    .call(|selector| {
                                        crate::initial_transcript_model(
                                            self.catalog,
                                            selector,
                                            admission,
                                            self.routes,
                                        )
                                    })
                                    .map_err(|_| MODEL_UNAVAILABLE)?,
                                None => return Err(MODEL_UNAVAILABLE),
                            }
                        }
                        Err(_) => return Err(MODEL_UNAVAILABLE),
                    }
                }
            }
            (Some(selector), None) => selector
                .call(|selector| match self.routes {
                    Some(scope) => selector.initial_model_for(admission, scope),
                    None => selector.initial_model(admission),
                })
                .map_err(|_| MODEL_UNAVAILABLE)?,
            (None, Some(_))
                if !matches!(self.session_default, SessionDefault::FixedCatalog)
                    || target.route.is_some()
                    || !matches!(
                        SessionModelFallback::for_call(context),
                        Some(SessionModelFallback::Initial)
                    ) =>
            {
                return Err(MODEL_UNAVAILABLE);
            }
            (None, _) => self
                .routes
                .map_or_else(
                    || self.catalog.effective_default(),
                    |scope| self.catalog.default_for(scope),
                )
                .ok_or(MODEL_UNAVAILABLE)?,
        };
        if let Some(route) = target.route.as_deref()
            && route != model.provider_id.as_deref().unwrap_or_default()
        {
            return Err(CoreError::InvalidConfig);
        }
        if model.provider_id.is_none() {
            return crate::resolve_model_reference(self.catalog, self.routes, model)
                .ok_or(MODEL_UNAVAILABLE);
        }
        Ok(model)
    }
}

impl LlmRuntimeApi for ScopedModelRuntime<'_> {
    /// 解析并绑定一次出站调用的路由。目录调用方可用 `options` 指定目标和控制项，
    /// 正式 Turn 使用调度器已核验的接入。`signal` 是附加取消令牌，与宿主上下文的令牌
    /// 和截止时间共同生效。调用方开始消费返回句柄的流时，运行时校验 `AdapterCall`。
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        signal: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move {
            if self.context.is_cancelled()
                || signal.as_ref().is_some_and(CancellationToken::is_cancelled)
            {
                return Err(CoreError::Cancelled);
            }
            if Instant::now() >= self.context.deadline {
                return Err(CoreError::Timeout);
            }
            let options = options.unwrap_or_default();
            let controls = options.controls.unwrap_or_default();
            let mut preference = None;
            let mut recovery = None;
            if controls.max_output_tokens_override == Some(0)
                || controls.stop.as_ref().is_some_and(|sequences| {
                    sequences.is_empty() || sequences.iter().any(String::is_empty)
                })
            {
                return Err(CoreError::InvalidConfig);
            }
            let session_events = self.events.as_ref().filter(|_| {
                SessionModelFallback::for_call(&self.context).is_some()
                    && core_runtime_services::llm::model_call_subagent().is_none()
            });
            let mut context = self.context.clone();
            let (route, budget, defaults) = match &self.source {
                RouteSource::Catalog(scope) => {
                    let project = scope.local_project(&self.context).await?;
                    let scope = scope.with_project(&project);
                    let config = scope.agent_config(&self.context);
                    if !context.model_single_shot() {
                        recovery = config
                            .recovery
                            .as_ref()
                            .and_then(|state| state.bind(&context));
                    }
                    preference = config.preference(&controls);
                    let target = config.resolve_target(options.target);
                    let selection = target.clone();
                    let model = match scope.target(target, &self.context).await {
                        Ok(model) => model,
                        Err(error) => {
                            if matches!(error, CoreError::Unavailable { .. }) {
                                let requested = selection.and_then(|target| {
                                    Some(ModelRef {
                                        provider_id: target.route,
                                        model_id: target.model_id?,
                                    })
                                });
                                scope.notify_missing(
                                    session_events,
                                    &self.context,
                                    requested.as_ref(),
                                );
                            }
                            return Err(error);
                        }
                    };
                    if let Some(project) = &project {
                        context.subject_id = project.owner_id.clone().into();
                        context.workspace_id = project.workspace_id.clone().map(Into::into);
                    }
                    if let Some(defaults) = &scope.call_defaults {
                        let Some(provider) = scope.routes.map_or_else(
                            || scope.catalog.resolve(&model),
                            |routes| scope.catalog.resolve_for(routes, &model),
                        ) else {
                            scope.notify_missing(session_events, &self.context, Some(&model));
                            return Err(MODEL_UNAVAILABLE);
                        };
                        let route = provider.bind_model()?;
                        let identity = provider.identity();
                        let routes = scope.routes.cloned();
                        let call_defaults = defaults
                            .call_async(|reader, _| async move {
                                reader.0.get(&model, routes.as_ref(), &identity).await
                            })
                            .await
                            .map_err(|_| MODEL_UNAVAILABLE)?
                            .map_err(|_| MODEL_UNAVAILABLE)?;
                        (route, None, call_defaults)
                    } else {
                        let route = match scope.routes {
                            Some(routes) => scope.catalog.bind_model_for(routes, &model),
                            None => scope.catalog.bind_model(&model),
                        };
                        if matches!(route, Err(ErrorCategory::Unavailable)) {
                            scope.notify_missing(session_events, &self.context, Some(&model));
                        }
                        let route = route?;
                        (route, None, ResolvedCallDefaults::default())
                    }
                }
                RouteSource::Turn { provider, budget } => {
                    if options.target.is_some() {
                        return Err(CoreError::InvalidConfig);
                    }
                    (
                        provider.bind_model()?,
                        Some(*budget),
                        ResolvedCallDefaults::default(),
                    )
                }
            };
            if route
                .protocol_profile()
                .is_some_and(|profile| !(self.codecs.contains)(profile))
            {
                return Err(CoreError::Unavailable {
                    code: PROTOCOL_PROFILE_UNREGISTERED,
                });
            }
            let mut defaults = defaults.controls;
            if route.protocol_profile() == Some("openai-chat") {
                // An explicit switch or effort overrides a conflicting catalog default.
                if controls.thinking == Some(ThinkingConfig::Disabled) {
                    defaults.effort_value = None;
                }
                if let (Some(effort), Some(thinking)) = (&controls.effort_value, defaults.thinking)
                    && (effort.0 == "none") != (thinking == ThinkingConfig::Disabled)
                {
                    defaults.thinking = None;
                }
            }
            let explicit_thinking = controls.thinking;
            let controls = merge_controls(controls, defaults);
            // Only these profiles carry RequestOverrides through to the encoder.
            let supported = supports_request_controls(route.protocol_profile());
            let features = &route.model_capabilities().protocol;
            if let Some(choice) = &controls.tool_choice {
                if !supported || !features.tool_choice {
                    return Err(CoreError::Unavailable {
                        code: "TOOL_CHOICE_UNSUPPORTED",
                    });
                }
                let parallel = match choice {
                    ToolChoice::Auto {
                        disable_parallel_tool_use,
                    }
                    | ToolChoice::Any {
                        disable_parallel_tool_use,
                    }
                    | ToolChoice::Tool {
                        disable_parallel_tool_use,
                        ..
                    } => disable_parallel_tool_use.is_some(),
                    ToolChoice::None => false,
                    _ => return Err(CoreError::InvalidConfig),
                };
                if parallel && !features.parallel_tool_calls {
                    return Err(CoreError::Unavailable {
                        code: "PARALLEL_TOOL_CALLS_UNSUPPORTED",
                    });
                }
            }
            if controls.output_format.is_some() && (!supported || !features.structured_outputs) {
                return Err(CoreError::Unavailable {
                    code: "OUTPUT_FORMAT_UNSUPPORTED",
                });
            }
            if controls.stop.is_some() && !route.supports_stop_sequences() {
                return Err(CoreError::Unavailable {
                    code: "STOP_SEQUENCES_UNSUPPORTED",
                });
            }
            let model = route.model_ref().clone();
            let capabilities = route.model_capabilities().clone();
            let request_log = self.request_log.clone();
            let events = session_events.and_then(|publisher| {
                if let Some(session) = &context.session_id {
                    publisher.available(session, &model, false);
                }
                crate::model_events::SessionModelEvents::for_call(
                    publisher.clone(),
                    &context,
                    model.clone(),
                )
            });
            Ok(crate::prepared_call::prepare_dispatch(
                ModelInfo {
                    model: model.clone(),
                    capabilities: capabilities.clone(),
                },
                RetryHint {
                    max_attempts: route.retry_max_attempts(),
                },
                route.publication_revision(),
                events,
                move |mut call, events| {
                    if let Some(id) = &context.session_id {
                        call.metadata.session_id = Some(id.as_str().to_owned());
                    }
                    let purpose = call.purpose;
                    let call_signal = call.signal.clone();
                    let mut controls = controls;
                    let recovery = recovery.filter(|_| purpose == CallPurpose::Primary);
                    if let Some(bound) = &recovery {
                        bound.adjust_effort(&capabilities, &mut controls, &mut preference);
                    }
                    let policy =
                        preference
                            .filter(|_| purpose == CallPurpose::Primary)
                            .map(|effort| {
                                crate::reasoning_policy::AgentPreference::apply(
                                    &context,
                                    &model,
                                    route.publication_revision(),
                                    &mut controls,
                                    explicit_thinking,
                                    effort,
                                )
                            });
                    // Share the pre-codec request with the writer, including large images.
                    let call = Arc::new(call);
                    let request_id = events
                        .and_then(|event| uuid::Uuid::parse_str(&event.model_request_id).ok())
                        .unwrap_or_else(uuid::Uuid::new_v4);
                    let recording = request_log.as_ref().and_then(|log| {
                        let session = context.session_id.as_ref()?;
                        let agent = core_runtime_services::llm::model_call_subagent();
                        let request = request_id.to_string();
                        log.call(|log, _| {
                            log.for_call(RequestInfo {
                                session,
                                request: &request,
                                source: call.metadata.query_source.as_deref().unwrap_or_else(
                                    || crate::call_log::query_source(&context, purpose),
                                ),
                                agent: agent.as_deref().or(call.metadata.agent_id.as_deref()),
                                model: &model.model_id,
                                call: &call,
                                controls: &controls,
                            })
                        })
                        .ok()
                        .flatten()
                    });
                    let source = stream_route(
                        route,
                        model.clone(),
                        context.clone(),
                        signal,
                        controls,
                        call,
                        budget,
                    );
                    let source = match recording {
                        Some(wrap) => wrap(source),
                        None => source,
                    };
                    let source = match events {
                        Some(events) => events.observe_retries(source),
                        None => source,
                    };
                    let source = crate::reasoning_policy::scope_stream(policy, source);
                    let source = crate::call_log::observe_stream(
                        source,
                        model,
                        context,
                        purpose,
                        call_signal,
                        request_id,
                    );
                    match recovery {
                        Some(recovery) => recovery.observe(&capabilities, source),
                        None => source,
                    }
                },
            ))
        })
    }

    /// 读取同一绑定快照的总上下文窗口及已声明的输入和输出上限。
    fn model_context_window(
        &self,
        target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            let (model, capabilities) = match &self.source {
                RouteSource::Catalog(scope) => {
                    let project = scope.local_project(&self.context).await?;
                    let scope = scope.with_project(&project);
                    let target = scope.agent_config(&self.context).resolve_target(target);
                    let model = scope.target(target, &self.context).await?;
                    let capabilities = scope
                        .catalog
                        .model_capabilities_for(scope.routes, &model)
                        .ok_or(MODEL_UNAVAILABLE)?;
                    (model, capabilities)
                }
                RouteSource::Turn { provider, .. } => {
                    if target.is_some() {
                        return Err(CoreError::InvalidConfig);
                    }
                    let route = provider.bind_model()?;
                    (
                        route.model_ref().clone(),
                        route.model_capabilities().clone(),
                    )
                }
            };
            // Older Codex-style provider settings often declare output limits while
            // omitting a context window. Keep those models usable by the kernel and
            // let the provider enforce any tighter server-side limit.
            const COMPAT_DEFAULT_CONTEXT_WINDOW: u32 = 128_000;
            let context_window = capabilities
                .context_window
                .filter(|size| *size > 0)
                .unwrap_or(COMPAT_DEFAULT_CONTEXT_WINDOW);
            Ok(ModelContextWindow {
                model,
                context_window,
                max_input_tokens: capabilities.max_input_tokens.filter(|size| *size > 0),
                max_output_tokens: capabilities.max_output_tokens.filter(|size| *size > 0),
            })
        })
    }

    fn register_codec(
        &self,
        profile: ProtocolProfile,
        codec: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        (self.codecs.register)(profile, codec)
    }
}

/// 逐字段合并调用控制项。显式提供的值优先，缺省项使用已绑定模型的默认值。
fn merge_controls(explicit: CallControls, mut defaults: CallControls) -> CallControls {
    defaults.temperature = explicit.temperature.or(defaults.temperature);
    defaults.top_p = explicit.top_p.or(defaults.top_p);
    defaults.stop = explicit.stop.or(defaults.stop);
    defaults.thinking = explicit.thinking.or(defaults.thinking);
    defaults.effort_value = explicit.effort_value.or(defaults.effort_value);
    defaults.max_output_tokens_override = explicit
        .max_output_tokens_override
        .or(defaults.max_output_tokens_override);
    defaults.enable_prompt_caching = explicit
        .enable_prompt_caching
        .or(defaults.enable_prompt_caching);
    defaults.skip_cache_write = explicit.skip_cache_write.or(defaults.skip_cache_write);
    defaults.tool_choice = explicit.tool_choice.or(defaults.tool_choice);
    defaults.output_format = explicit.output_format.or(defaults.output_format);
    defaults.speed = explicit.speed.or(defaults.speed);
    defaults.transport = explicit.transport.or(defaults.transport);
    defaults
}

/// 根据已绑定的模型能力校验输入和预算，再将出站结果转成统一的模型分片。
///
/// 结构化 Chat 调用可直接传入工具定义和接收工具参数增量。已接纳的 Turn 使用
/// 内核分发路径，沿用该轮固定的工具能力和预算。两条路径都以一个终态交付已知用量。
fn stream_route(
    mut route: BoundRoute,
    model: ModelRef,
    mut context: CallContext,
    signal: Option<CancellationToken>,
    controls: CallControls,
    call: Arc<AdapterCall>,
    turn: Option<TurnBudget>,
) -> ChunkStream {
    Box::pin(async_stream::stream! {
        if context.is_cancelled() || call.signal.is_cancelled()
            || signal.as_ref().is_some_and(CancellationToken::is_cancelled)
        {
            yield Chunk::Finish(Err(ErrorCategory::Cancelled.into()));
            return;
        }
        let attempts = call.budget.as_ref().map_or(route.retry_max_attempts(), |budget| {
            context.deadline = context.deadline.min(budget.deadline);
            budget.max_attempts.min(route.retry_max_attempts())
        });
        let attempts = context.model_max_attempts().map_or(attempts, |limit| limit.min(attempts));
        context.set_model_max_attempts(attempts);
        if call.purpose != CallPurpose::Primary {
            context.enforce_model_single_shot();
        }
        if context.model_single_shot() {
            context.set_model_max_attempts(NonZeroU32::MIN);
        }
        if call.purpose == CallPurpose::AutoClassifier {
            context.deadline = context.deadline.min(Instant::now() + Duration::from_secs(8));
        }
        if Instant::now() >= context.deadline {
            yield Chunk::Finish(Err(ErrorCategory::Timeout.into()));
            return;
        }
        let capabilities = route.model_capabilities();
        let output_limit = controls.max_output_tokens_override
            .or(capabilities.max_output_tokens);
        let output_limit = match (output_limit, capabilities.max_output_tokens) {
            (Some(limit), Some(maximum)) => Some(limit.min(maximum)),
            _ => output_limit,
        };
        let supports_controls = supports_request_controls(route.protocol_profile());
        let explicit_output = controls.max_output_tokens_override.is_some();
        let checked_output = if turn.is_some_and(|budget| budget.tokens == 0) {
            Some(0)
        } else if supports_controls && !explicit_output {
            None
        } else {
            output_limit
        };
        let overrides = if supports_controls {
            let remaining_context_tokens = capabilities.context_window.map(u64::from)
                .zip(call.metadata.input_token_count)
                .map(|(window, input)| window.saturating_sub(input));
            RequestOverrides::from_call(&controls, remaining_context_tokens)
        } else {
            RequestOverrides { stop: controls.stop.clone(), ..RequestOverrides::default() }
        };
        let has_tools = !call.tools.is_empty();
        if supports_controls && let Err(error) = agent_model_inference_support::openai::validate_constraints(&call, &controls) {
            yield Chunk::Finish(Err(error.into()));
            return;
        }
        for control in unsupported_controls(&controls, supports_controls, &call) {
            yield Chunk::Extension {
                block_index: None,
                kind: "control.degraded".into(),
                payload: serde_json::json!({"control": control, "reason": "unsupported_by_adapter"}),
            };
        }
        // Bound Turns use the kernel request to preserve their admitted tool set and budget.
        let use_structured = turn.is_none() && (has_tools || supports_controls);
        if use_structured {
            let result = require_text(capabilities, !call.system.is_empty() || !call.messages.is_empty())
                .map_err(CallFailure::from)
                .and_then(|()| validate_window(capabilities, call.metadata.input_token_count, checked_output).map_err(CallFailure::from));
            if let Err(failure) = result {
                yield Chunk::Finish(Err(failure));
                return;
            }
            if !supports_controls && call.task_budget.is_some() {
                yield Chunk::Finish(Err(ErrorCategory::Validation.into()));
                return;
            }
            let input_signal = call.signal.clone();
            let generation = route.publication_revision();
            let source = match route.dispatch_structured(
                call.as_ref().clone(),
                context.clone(),
                output_limit.map_or(u64::MAX, u64::from),
            ) {
                Ok(source) => Some(source),
                Err(ErrorCategory::Validation) if !has_tools => None,
                Err(error) => {
                    yield Chunk::Finish(Err(error.into()));
                    return;
                }
            };
            if let Some(mut source) = source {
                observe_attempt(AttemptEvent::Start);
                let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(context.deadline));
                tokio::pin!(deadline);
                loop {
                    let mut chunk = tokio::select! {
                        biased;
                        _ = context.cancellation_token.cancelled() => Chunk::Finish(Err(ErrorCategory::Cancelled.into())),
                        _ = cancelled(signal.as_ref()) => Chunk::Finish(Err(ErrorCategory::Cancelled.into())),
                        _ = input_signal.cancelled() => Chunk::Finish(Err(ErrorCategory::Cancelled.into())),
                        _ = &mut deadline => Chunk::Finish(Err(ErrorCategory::Timeout.into())),
                        item = overrides.scope(source.next()) => item.unwrap_or_else(|| {
                            Chunk::Finish(Err(Truncation::InternalStream.failure().into()))
                        }),
                    };
                    match &mut chunk {
                        Chunk::Start(header) => {
                            header.generation = generation;
                            if header.resolved_model_id != model.model_id {
                                header.logical_model_id = Some(model.model_id.clone());
                            }
                        }
                        Chunk::TextDelta { text, .. } if !has_tools => context.emit_token(text),
                        _ => {}
                    }
                    let finished = matches!(chunk, Chunk::Finish(_));
                    yield chunk;
                    if finished { return; }
                }
            }
        }
        let messages = match validate_call(&call, route.model_capabilities(), checked_output, turn.is_some()) {
            Ok(messages) => messages,
            Err(failure) => {
                yield Chunk::Finish(Err(failure));
                return;
            }
        };
        let request = KernelModelRequest {
            messages: &messages,
            remaining_tokens: output_limit.map_or(u64::MAX, u64::from)
                .min(turn.map_or(u64::MAX, |budget| budget.tokens)),
            remaining_cost_micros: turn.map_or(0, |budget| budget.cost_micros),
        };
        let generation = route.publication_revision();
        let source = dispatch_bound(route, request, context, signal, Some(call.signal.clone()), turn.is_none());
        let mut source = match turn.and_then(|budget| budget.observe) {
            Some(observe) => observe(source),
            None => source,
        };
        let mut completed = BTreeMap::new();
        while let Some(chunk) = overrides.scope(source.next()).await {
            match chunk {
                ModelChunk::Start(header) => {
                    let resolved_model_id = header.model_id.unwrap_or_else(|| model.model_id.clone());
                    let logical_model_id = (resolved_model_id != model.model_id)
                        .then(|| model.model_id.clone());
                    yield Chunk::Start(BlockHeader {
                        attempt_id: 1,
                        message_id: None,
                        model_request_id: header.message_id,
                        generation,
                        resolved_model_id,
                        resolved_model_name: None,
                        logical_model_id,
                        logical_model_name: None,
                    });
                }
                ModelChunk::TextDelta { block_index, text } => {
                    yield Chunk::TextDelta { block_index, text };
                }
                ModelChunk::BlockCompleted { block_index, block, .. } => {
                    let block = domain_block(block);
                    completed.insert(block_index, block.clone());
                    yield Chunk::BlockCompleted { block_index, block };
                }
                ModelChunk::Finish(result) => {
                    let result = result.map(|reply| {
                        let mut reply = domain_reply(reply);
                        // 回调可能在上游终态里改写或追加内容块；只有终态本身没有
                        // 内容时才回退到流式阶段汇总的块。
                        if turn.is_none() && !completed.is_empty() && reply.content.is_empty() {
                            reply.content = std::mem::take(&mut completed).into_values().collect();
                        }
                        reply
                    }).map_err(CallFailure::from);
                    if let Ok(reply) = &result {
                        yield Chunk::Usage(reply.usage.clone());
                    }
                    yield Chunk::Finish(result);
                    return;
                }
            }
        }
    })
}

/// 首次轮询时启动已绑定的适配器，检查截止时间和宿主、准备、请求三个来源的取消信号。
/// `emit_tokens` 控制是否经上下文转发文本。AgentLoop 直接消费流中的文本增量。
fn dispatch_bound(
    mut route: BoundRoute,
    request: KernelModelRequest<'_>,
    context: CallContext,
    prepare_signal: Option<CancellationToken>,
    input_signal: Option<CancellationToken>,
    emit_tokens: bool,
) -> core_contracts::ModelChunkStream<'_> {
    Box::pin(async_stream::stream! {
        let mut source = match route.dispatch_chunks(request, context.clone()) {
            Ok(source) => source,
            Err(error) => {
                yield ModelChunk::Finish(Err(error.into()));
                return;
            }
        };
        observe_attempt(AttemptEvent::Start);
        let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(context.deadline));
        tokio::pin!(deadline);
        loop {
            let chunk = tokio::select! {
                biased;
                _ = context.cancellation_token.cancelled() => ModelChunk::Finish(Err(ErrorCategory::Cancelled.into())),
                _ = cancelled(prepare_signal.as_ref()) => ModelChunk::Finish(Err(ErrorCategory::Cancelled.into())),
                _ = cancelled(input_signal.as_ref()) => ModelChunk::Finish(Err(ErrorCategory::Cancelled.into())),
                _ = &mut deadline => ModelChunk::Finish(Err(ErrorCategory::Timeout.into())),
                item = source.next() => item.unwrap_or_else(|| {
                    ModelChunk::Finish(Err(Truncation::InternalStream.failure()))
                }),
            };
            if emit_tokens && let ModelChunk::TextDelta { text, .. } = &chunk {
                context.emit_token(text);
            }
            let finished = matches!(chunk, ModelChunk::Finish(_));
            yield chunk;
            if finished {
                return;
            }
        }
    })
}

async fn cancelled(signal: Option<&CancellationToken>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

/// 在宿主提供可信输入计数时，区分输入超窗和输入加输出上限超窗。
fn validate_window(
    capabilities: &ModelCapabilities,
    input: Option<u64>,
    output_limit: Option<u32>,
) -> Result<(), ModelFailure> {
    if output_limit == Some(0) {
        return Err(ErrorCategory::Validation.into());
    }
    let Some(input) = input else { return Ok(()) };
    if capabilities
        .max_input_tokens
        .is_some_and(|limit| input > u64::from(limit))
    {
        return Err(ModelFailure::from_detail(
            ModelFailureDetail::ContextWindowExceeded,
        ));
    }
    if let Some(window) = capabilities.context_window.map(u64::from) {
        if input > window {
            return Err(ModelFailure::from_detail(
                ModelFailureDetail::ContextWindowExceeded,
            ));
        }
        if output_limit.is_some_and(|limit| input.saturating_add(u64::from(limit)) > window) {
            return Err(ModelFailure::from_detail(
                ModelFailureDetail::OutputLimitExceedsWindow,
            ));
        }
    }
    Ok(())
}

/// 按绑定模型的 `capabilities` 和生效的 `output_limit` 校验实际请求，返回内核消息。
/// `from_turn` 表示请求来自已核验的正式 Turn，允许投影其工具调用历史。
fn validate_call(
    call: &AdapterCall,
    capabilities: &ModelCapabilities,
    output_limit: Option<u32>,
    from_turn: bool,
) -> Result<Vec<KernelMessage>, CallFailure> {
    require_text(
        capabilities,
        !call.system.is_empty() || !call.messages.is_empty(),
    )?;
    validate_window(capabilities, call.metadata.input_token_count, output_limit)?;
    // 当前内核适配器仅支持归一化文本和内置工具。
    if !call.tools.is_empty() || call.task_budget.is_some() {
        return Err(ErrorCategory::Validation.into());
    }
    let mut messages = Vec::with_capacity(call.system.len() + call.messages.len());
    messages.extend(
        call.system
            .iter()
            .map(|block| KernelMessage::System(block.text.clone())),
    );
    for message in &call.messages {
        let normalized;
        let content = match &message.content {
            MessageContent::Blocks(blocks)
                if blocks.iter().any(|block| {
                    matches!(
                        block,
                        ContentBlock::Extension { block_type, .. }
                            if block_type == CONTEXT_ATTACHMENT_BLOCK
                    )
                }) =>
            {
                let blocks: Vec<_> = blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Extension {
                            block_type,
                            payload,
                        } if block_type == CONTEXT_ATTACHMENT_BLOCK => {
                            context_attachment_text(payload).map(|text| ContentBlock::Text {
                                text: text.to_owned(),
                                citations: None,
                                cache_control: None,
                            })
                        }
                        block => Some(block.clone()),
                    })
                    .collect();
                if blocks.is_empty() {
                    continue;
                }
                normalized = MessageContent::Blocks(blocks);
                &normalized
            }
            content => content,
        };
        if from_turn && let MessageContent::Blocks(blocks) = content {
            match (&message.role, blocks.as_slice()) {
                (
                    Role::Assistant,
                    [
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        },
                    ],
                ) => {
                    messages.push(KernelMessage::ToolCall(kernel_tool(
                        id.clone(),
                        name,
                        input,
                    )?));
                    continue;
                }
                (
                    Role::User,
                    [
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        },
                    ],
                ) => {
                    let feedback = match (content, is_error) {
                        (Some(MessageContent::Text(text)), Some(false)) => {
                            TextToolFeedback::Completed(text.clone())
                        }
                        (None, Some(true)) => TextToolFeedback::Denied,
                        _ => return Err(ErrorCategory::Validation.into()),
                    };
                    messages.push(KernelMessage::ToolResult {
                        call_id: tool_use_id.clone(),
                        feedback,
                    });
                    continue;
                }
                (
                    Role::User,
                    [
                        ContentBlock::Extension {
                            block_type,
                            payload,
                        },
                    ],
                ) => {
                    let text = payload
                        .as_str()
                        .ok_or(ErrorCategory::Validation)?
                        .to_owned();
                    messages.push(match block_type.as_str() {
                        "kernel.system" => KernelMessage::System(text),
                        "kernel.retrieved_context" => KernelMessage::RetrievedContext(text),
                        _ => return Err(ErrorCategory::Validation.into()),
                    });
                    continue;
                }
                _ => {}
            }
        }
        let text = match content {
            MessageContent::Text(text) => text.clone(),
            MessageContent::Blocks(blocks) => {
                let mut text = String::new();
                for block in blocks {
                    let ContentBlock::Text {
                        text: block_text, ..
                    } = block
                    else {
                        return Err(ErrorCategory::Validation.into());
                    };
                    text.push_str(block_text);
                }
                text
            }
        };
        messages.push(match message.role {
            Role::User => KernelMessage::User(text),
            Role::Assistant => KernelMessage::Assistant(text),
            _ => return Err(ErrorCategory::Validation.into()),
        });
    }
    Ok(messages)
}

fn require_text(capabilities: &ModelCapabilities, has_text: bool) -> Result<(), ErrorCategory> {
    if has_text
        && capabilities
            .input_modalities
            .as_ref()
            .is_some_and(|supported| !supported.contains(&Modality::Text))
    {
        return Err(ErrorCategory::Validation);
    }
    Ok(())
}

fn supports_request_controls(profile: Option<&str>) -> bool {
    matches!(profile, Some("openai-chat" | "openai-responses"))
}

fn has_cache_hint(content: &MessageContent) -> bool {
    let MessageContent::Blocks(blocks) = content else {
        return false;
    };
    blocks.iter().any(|block| match block {
        ContentBlock::Text { cache_control, .. }
        | ContentBlock::Image { cache_control, .. }
        | ContentBlock::ToolUse { cache_control, .. } => cache_control.is_some(),
        ContentBlock::ToolResult {
            cache_control,
            content,
            ..
        } => cache_control.is_some() || content.as_ref().is_some_and(has_cache_hint),
        _ => false,
    })
}

fn unsupported_controls(
    controls: &CallControls,
    supports_controls: bool,
    call: &AdapterCall,
) -> impl Iterator<Item = &'static str> {
    [
        (
            controls.thinking.is_some() && !supports_controls,
            "thinking",
        ),
        (
            controls.effort_value.is_some() && !supports_controls,
            "effort_value",
        ),
        (
            controls.enable_prompt_caching == Some(true) || controls.skip_cache_write == Some(true),
            "prompt_caching",
        ),
        (controls.speed.is_some(), "speed"),
        (
            supports_controls
                && (call.tools.iter().any(|t| t.cache_control.is_some())
                    || call.system.iter().any(|s| s.cache_control.is_some())
                    || call.messages.iter().any(|m| has_cache_hint(&m.content))),
            "cache_control",
        ),
        (
            supports_controls && call.tools.iter().any(|t| t.defer_loading == Some(true)),
            "defer_loading",
        ),
        (
            supports_controls
                && call
                    .tools
                    .iter()
                    .any(|t| t.eager_input_streaming == Some(true)),
            "eager_input_streaming",
        ),
        (
            match controls.transport {
                Some(TransportPreference::Stream | TransportPreference::NonStream) => {
                    !supports_controls
                }
                _ => false,
            },
            "transport",
        ),
        (
            controls.temperature.is_some() && !supports_controls,
            "temperature",
        ),
        (controls.top_p.is_some() && !supports_controls, "top_p"),
    ]
    .into_iter()
    .filter_map(|(requested, control)| requested.then_some(control))
}

fn text_block(text: String) -> ContentBlock {
    ContentBlock::Text {
        text,
        citations: None,
        cache_control: None,
    }
}

fn tool_block(id: String, name: String, input: serde_json::Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id,
        name,
        input,
        caller: None,
        cache_control: None,
    }
}

fn domain_block(block: ModelContentBlock) -> ContentBlock {
    match block {
        ModelContentBlock::Text { text } => text_block(text),
        ModelContentBlock::ToolUse { id, name, input } => tool_block(id, name, input),
    }
}

fn domain_reply(reply: core_contracts::ModelReply) -> ModelReply {
    let (block, finish) = match reply.action {
        ModelAction::Final(text) => (text_block(text), StopReason::EndTurn),
        ModelAction::TextTool(call) => (
            tool_block(
                call.call_id,
                tool_execution_contracts::services::text_tool_name(call.operation).into(),
                serde_json::json!({"text": call.text}),
            ),
            StopReason::ToolUse,
        ),
    };
    ModelReply {
        message_id: None,
        content: vec![block],
        usage: reply.usage,
        finish,
    }
}
