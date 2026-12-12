//! 测试用假模型：注册进真实 `LlmRuntime` 目录的 `ModelAdapter`，录下收到的请求并按脚本回复。
//!
//! 单元测试与装配测试共用：请求内容与调用上下文都从录下的记录断言。

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelCapabilities, ModelChunk, ModelChunkStream, ModelFailure, ModelProviderInfo, ModelRef,
    ModelReply, ModelRole, ModelRouteScope, SessionId, TextOperation, TextProviderIdentity,
    TextToolCall, TurnId,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::ThinkingConfig;
use model_access_contracts::services::{
    AdapterHandle, AdapterRegistration, BoundModelRoute, BoundRouteBackend, LlmRuntime,
    ModelBackend, ModelProviderService, ModelRuntimeBackend, ScopedAdapterHandle,
};
use model_access_contracts::{ModelSelectionBackend, SessionModelChoice};
use model_access_contracts::{ModelSelectionCatalog, ModelSelectionCommit, ModelSelectionError};
use model_providers_contracts::model_defaults::RequestOverrides;
use model_selection_contracts::services::ModelSelector;

use crate::support::model_ref;

/// 假模型收到的一次调用：请求内容，以及调用上下文里与本次调用有关的字段。
#[derive(Clone, Debug)]
pub struct RecordedModelCall {
    pub model: &'static str,
    pub messages: Vec<KernelMessage>,
    pub remaining_tokens: u64,
    pub session_id: Option<SessionId>,
    pub turn_id: Option<TurnId>,
    pub single_shot: bool,
    pub max_attempts: Option<NonZeroU32>,
    pub deadline: Instant,
    pub received_at: Instant,
    /// 调用发生时生效的思考开关：`Some(false)` 表示调用方要求关闭思考，`None` 表示没有要求。
    pub thinking: Option<bool>,
    /// 调用发生时生效的推理强度；没有要求时为 `None`。
    pub reasoning_effort: Option<String>,
}

/// 所有假模型共用的调用记录。
pub type ModelCallLog = Arc<Mutex<Vec<RecordedModelCall>>>;

/// 假模型的回复脚本。
#[derive(Clone, Copy)]
pub enum Reply {
    /// 立即回复一段文本。
    Text(&'static str),
    /// 第一次调用回复第一段文本，之后的调用都回复第二段文本。
    Then(&'static str, &'static str),
    /// 等待一段时间后再回复文本，用来观察调用方是否等待、是否取消。
    After(Duration, &'static str),
    /// 回复一个工具调用，而不是文本。
    Tool,
    /// 调用失败。
    Fail,
    /// 前若干次调用以指定分类失败，之后的调用回复文本；用来观察调用方是否换一种方式重试。
    Reject {
        times: u32,
        category: ErrorCategory,
        then: &'static str,
    },
    /// 永不回复。
    Hang,
}

/// 假模型适配器：录下请求，按脚本回复。
#[derive(Clone)]
pub struct FakeModel {
    model_id: &'static str,
    role: ModelRole,
    reply: Reply,
    calls: ModelCallLog,
}

impl FakeModel {
    /// 这个模型的调用记录。
    pub fn calls(&self) -> ModelCallLog {
        self.calls.clone()
    }
}

impl ModelAdapter for FakeModel {
    fn model_roles(&self) -> &[ModelRole] {
        std::slice::from_ref(&self.role)
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.calls.lock().unwrap().push(RecordedModelCall {
            model: self.model_id,
            messages: request.messages.to_vec(),
            remaining_tokens: request.remaining_tokens,
            session_id: context.session_id.clone(),
            turn_id: context.turn_id.clone(),
            single_shot: context.model_single_shot(),
            max_attempts: context.model_max_attempts(),
            deadline: context.deadline,
            received_at: Instant::now(),
            thinking: RequestOverrides::current()
                .thinking
                .map(|thinking| thinking != ThinkingConfig::Disabled),
            reasoning_effort: RequestOverrides::current().reasoning_effort,
        });
        match self.reply {
            Reply::Text(text) => finished(Ok(text_reply(ModelAction::Final(text.into())))),
            Reply::Then(first, later) => {
                let reply = if self.calls.lock().unwrap().len() == 1 {
                    first
                } else {
                    later
                };
                finished(Ok(text_reply(ModelAction::Final(reply.into()))))
            }
            Reply::After(delay, text) => Box::pin(stream::once(async move {
                tokio::time::sleep(delay).await;
                ModelChunk::Finish(Ok(text_reply(ModelAction::Final(text.into()))))
            })),
            Reply::Tool => finished(Ok(text_reply(ModelAction::TextTool(TextToolCall {
                call_id: "call-1".into(),
                operation: TextOperation::SaveArtifact,
                text: "not a title".into(),
            })))),
            Reply::Fail => finished(Err(ModelFailure::from(ErrorCategory::Unavailable))),
            Reply::Reject {
                times,
                category,
                then,
            } => {
                if self.calls.lock().unwrap().len() <= times as usize {
                    finished(Err(ModelFailure::from(category)))
                } else {
                    finished(Ok(text_reply(ModelAction::Final(then.into()))))
                }
            }
            Reply::Hang => Box::pin(stream::pending()),
        }
    }
}

fn text_reply(action: ModelAction) -> ModelReply {
    ModelReply {
        action,
        usage: Default::default(),
    }
}

fn finished(result: Result<ModelReply, ModelFailure>) -> ModelChunkStream<'static> {
    Box::pin(stream::iter([ModelChunk::Finish(result)]))
}

/// 在 `test` 接入下声明一个假模型，它的调用记进 `calls`。
pub fn fake_model(
    model_id: &'static str,
    role: ModelRole,
    reply: Reply,
    calls: &ModelCallLog,
) -> FakeModel {
    FakeModel {
        model_id,
        role,
        reply,
        calls: calls.clone(),
    }
}

/// 用一组假模型构造目录：第一个模型是部署默认。
pub fn fake_catalog(models: &[FakeModel]) -> LlmRuntime {
    let default = model_ref(models[0].model_id);
    let providers = vec![ModelProviderInfo {
        id: "test".into(),
        name: "test provider".into(),
        models: models
            .iter()
            .map(|model| model.model_id.to_owned())
            .collect(),
        default_model: models[0].model_id.to_owned(),
    }];
    let services = models
        .iter()
        .map(|model| {
            let adapter = Arc::new(model.clone()) as Arc<dyn ModelAdapter>;
            (
                model_ref(model.model_id),
                ModelProviderService::new(AdapterBackend {
                    model: model_ref(model.model_id),
                    capabilities: ModelCapabilities::default(),
                    adapter,
                }),
            )
        })
        .collect();
    let adapters = models
        .iter()
        .map(|model| {
            (
                model_ref(model.model_id),
                Arc::new(model.clone()) as Arc<dyn ModelAdapter>,
            )
        })
        .collect();
    LlmRuntime::new(Arc::new(FakeCatalog {
        default,
        providers,
        services,
        adapters,
    }))
}

/// 空目录：没有任何可用模型，用来验证模型不可用时的行为。
pub fn empty_catalog(default: ModelRef) -> LlmRuntime {
    LlmRuntime::new(Arc::new(FakeCatalog {
        default,
        providers: Vec::new(),
        services: BTreeMap::new(),
        adapters: BTreeMap::new(),
    }))
}

/// 选模假件：任意角色、任意会话都解析到给定模型。
struct FixedSelection {
    model: ModelRef,
}

impl ModelSelectionBackend for FixedSelection {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Ok(SessionModelChoice {
            model: self.model.clone(),
            stored: None,
            revision: None,
        })
    }

    fn select_for_session(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
        _model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(Some(self.model.clone()))
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }
}

/// 与 `fake_catalog` 配套的选模假件：小模型角色优先，否则用部署默认（第一个）模型。
pub fn fake_selector(models: &[FakeModel]) -> ModelSelector {
    let preferred = models
        .iter()
        .find(|model| model.role == ModelRole::Small)
        .unwrap_or(&models[0]);
    fixed_selector(model_ref(preferred.model_id))
}

/// 选模假件：任意角色都解析到给定模型。
pub fn fixed_selector(model: ModelRef) -> ModelSelector {
    ModelSelector::new(FixedSelection { model })
}

/// 把假模型的 `ModelAdapter` 包装成目录返回的 provider 服务。
struct AdapterBackend {
    model: ModelRef,
    capabilities: ModelCapabilities,
    adapter: Arc<dyn ModelAdapter>,
}

impl ModelBackend for AdapterBackend {
    fn is_active(&self) -> bool {
        true
    }

    fn bind_model(&self) -> Result<BoundModelRoute, ErrorCategory> {
        Ok(BoundModelRoute::new(BoundFakeModel {
            model: self.model.clone(),
            capabilities: self.capabilities.clone(),
            adapter: self.adapter.clone(),
        }))
    }

    fn preflight(
        &self,
        _request: &KernelModelRequest<'_>,
        _context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        Ok(())
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        None
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        None
    }

    fn pins_dispatch_configuration(&self) -> bool {
        false
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.adapter.stream(request, context)
    }

    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> model_access_contracts::services::ModelFuture<'a> {
        // 非流式调用：把假适配器的流收集到结束帧。
        Box::pin(async move {
            let mut chunks = self.adapter.stream(request, context);
            while let Some(chunk) = chunks.next().await {
                if let ModelChunk::Finish(reply) = chunk {
                    return reply;
                }
            }
            Err(ModelFailure::from(ErrorCategory::Unavailable))
        })
    }
}

/// 测试用的模型目录：只实现查询，注册与路由变更不会被调用。
struct FakeCatalog {
    default: ModelRef,
    providers: Vec<ModelProviderInfo>,
    services: BTreeMap<ModelRef, ModelProviderService>,
    adapters: BTreeMap<ModelRef, Arc<dyn ModelAdapter>>,
}

impl FakeCatalog {
    /// 绑定到一个固定模型：能力取默认值，重试一次。
    fn bind(&self, model: &ModelRef) -> Result<BoundModelRoute, ErrorCategory> {
        let adapter = self
            .adapters
            .get(model)
            .cloned()
            .ok_or(ErrorCategory::Unavailable)?;
        Ok(BoundModelRoute::new(BoundFakeModel {
            model: model.clone(),
            capabilities: ModelCapabilities::default(),
            adapter,
        }))
    }
}

/// 已绑定的假模型路由：把分派原样转给假适配器。
struct BoundFakeModel {
    model: ModelRef,
    capabilities: ModelCapabilities,
    adapter: Arc<dyn ModelAdapter>,
}

impl BoundRouteBackend for BoundFakeModel {
    fn model_ref(&self) -> &ModelRef {
        &self.model
    }

    fn model_capabilities(&self) -> &ModelCapabilities {
        &self.capabilities
    }

    fn retry_max_attempts(&self) -> NonZeroU32 {
        NonZeroU32::new(1).expect("one retry attempt")
    }

    fn publication_revision(&self) -> Option<[u8; 32]> {
        None
    }

    fn protocol_profile(&self) -> Option<&str> {
        None
    }

    fn dispatch_chunks<'a>(
        &'a mut self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> Result<ModelChunkStream<'a>, ErrorCategory> {
        Ok(self.adapter.stream(request, context))
    }
}

impl ModelSelectionCatalog for FakeCatalog {
    fn deployment_default(&self) -> &ModelRef {
        &self.default
    }

    fn is_available(&self, model: &ModelRef) -> bool {
        self.services.contains_key(model)
    }

    fn role_model(
        &self,
        _scope: Option<&ModelRouteScope>,
        _preferred_provider: Option<&str>,
        role: ModelRole,
    ) -> Option<ModelRef> {
        self.adapters
            .iter()
            .find(|(_, adapter)| adapter.model_roles().contains(&role))
            .map(|(model, _)| model.clone())
            .or_else(|| {
                self.is_available(&self.default)
                    .then(|| self.default.clone())
            })
    }

    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        if self.services.contains_key(model) {
            commit()
        } else {
            Err(ModelSelectionError::ModelUnavailable)
        }
    }
}

impl ModelRuntimeBackend for FakeCatalog {
    fn default_model(&self) -> &ModelRef {
        &self.default
    }

    fn effective_default(&self) -> Option<ModelRef> {
        Some(self.default.clone())
    }

    fn providers(&self) -> Vec<ModelProviderInfo> {
        self.providers.clone()
    }

    fn providers_for(&self, _scope: &ModelRouteScope) -> Vec<ModelProviderInfo> {
        self.providers.clone()
    }

    fn resolve(&self, model: &ModelRef) -> Option<ModelProviderService> {
        self.services.get(model).cloned()
    }

    fn resolve_for(
        &self,
        _scope: &ModelRouteScope,
        model: &ModelRef,
    ) -> Option<ModelProviderService> {
        self.services.get(model).cloned()
    }

    fn default_for(&self, _scope: &ModelRouteScope) -> Option<ModelRef> {
        Some(self.default.clone())
    }

    fn resolve_unique_approval_identity(
        &self,
        _identity: &TextProviderIdentity,
    ) -> Option<ModelProviderService> {
        None
    }

    fn resolve_unique_approval_identity_for(
        &self,
        _scope: &ModelRouteScope,
        _identity: &TextProviderIdentity,
    ) -> Option<ModelProviderService> {
        None
    }

    fn bind_model(&self, model: &ModelRef) -> Result<BoundModelRoute, ErrorCategory> {
        self.bind(model)
    }

    fn bind_model_for(
        &self,
        _scope: &ModelRouteScope,
        model: &ModelRef,
    ) -> Result<BoundModelRoute, ErrorCategory> {
        self.bind(model)
    }

    fn model_capabilities_for(
        &self,
        _scope: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> Option<ModelCapabilities> {
        self.adapters
            .contains_key(model)
            .then(ModelCapabilities::default)
    }

    fn register_adapter(
        &self,
        _provider: ModelProviderInfo,
        _adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<AdapterHandle, ErrorCategory> {
        unimplemented!("the fake catalog does not register adapters")
    }

    fn register_adapters(
        &self,
        _registrations: Vec<AdapterRegistration>,
        _unlisted_provider_ids: &[String],
    ) -> Result<Vec<AdapterHandle>, ErrorCategory> {
        unimplemented!("the fake catalog does not register adapters")
    }

    fn replace_registered_adapters(
        &self,
        _handles: &mut Vec<AdapterHandle>,
        _registrations: Vec<AdapterRegistration>,
        _unlisted_provider_ids: &[String],
    ) -> Result<(), ErrorCategory> {
        unimplemented!("the fake catalog does not register adapters")
    }

    fn replace_registered_adapters_with_default(
        &self,
        _handles: &mut Vec<AdapterHandle>,
        _registrations: Vec<AdapterRegistration>,
        _unlisted_provider_ids: &[String],
        _default: Option<ModelRef>,
    ) -> Result<(), ErrorCategory> {
        unimplemented!("the fake catalog does not register adapters")
    }

    fn register_scoped_adapters(
        &self,
        _scope: &ModelRouteScope,
        _registrations: Vec<AdapterRegistration>,
        _shadowed_provider_ids: Vec<String>,
    ) -> Result<ScopedAdapterHandle, ErrorCategory> {
        unimplemented!("the fake catalog does not register adapters")
    }

    fn register_scoped_adapters_with_visibility(
        &self,
        _scope: &ModelRouteScope,
        _registrations: Vec<AdapterRegistration>,
        _shadowed_provider_ids: Vec<String>,
        _unlisted_provider_ids: &[String],
    ) -> Result<ScopedAdapterHandle, ErrorCategory> {
        unimplemented!("the fake catalog does not register adapters")
    }

    fn with_pinned_model(
        &self,
        _scope: Option<&ModelRouteScope>,
        _model: &ModelRef,
        _identity: &TextProviderIdentity,
        commit: &mut dyn FnMut(),
    ) {
        commit();
    }
}

/// 假模型收到的用户消息文本（系统提示之后的唯一一条消息）。
pub fn user_text(call: &RecordedModelCall) -> &str {
    match call.messages.as_slice() {
        [KernelMessage::System(_), KernelMessage::User(text)] => text,
        other => panic!("请求应是系统提示加一条用户消息，实际：{other:?}"),
    }
}

/// 目前为止录下的调用。
pub fn recorded_calls(log: &ModelCallLog) -> Vec<RecordedModelCall> {
    log.lock().unwrap().clone()
}
