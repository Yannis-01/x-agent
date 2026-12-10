//! 只声明窗口的模型服务替身：窗口查询走 `model_context_window`，不碰推理与编解码。
//!
//! 上下文与自动压缩的窗口上限以模型服务为准，测试用这里的最小替身验证「模型服务优先」
//! 以及「模型服务声明不全时的输入端兜底」。

use agent_runtime_contracts::TurnAdmissionScope;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext, ResourceError};
use core_contracts::{CallContext, ModelRef, ModelRole, ModelRouteScope, SessionId};
use model_access_contracts::inference::{
    CodecHandle, CoreError, LlmRuntimeApi, ModelContextWindow, ModelTargetOptions,
    PrepareCallOptions, PreparedCall, ProtocolCodec, ProtocolProfile, RuntimeFuture,
};
use model_access_contracts::{
    LlmRuntimeBinder, LlmRuntimeService, ModelSelectionBackend, ModelSelectionError,
    SessionModelChoice,
};
use model_selection_contracts::services::ModelSelector;
use model_selection_contracts::{
    TranscriptModelFuture, TranscriptModelReader, TranscriptModelSelection,
};
use std::sync::Arc;

const MODEL_UNAVAILABLE: CoreError = CoreError::Unavailable {
    code: "MODEL_UNAVAILABLE",
};

/// 替身模型服务与转录模型共用的模型引用。
pub fn model_a() -> ModelRef {
    ModelRef {
        provider_id: Some("test".to_owned()),
        model_id: "model-a".to_owned(),
    }
}

/// 模型服务替身：窗口与输出上限由构造参数决定，其余能力不支持。
#[derive(Clone)]
pub struct WindowModel {
    context_window: u32,
    max_output_tokens: Option<u32>,
    /// 为真时拒绝按会话解析模型（`model_context_window(None)`），只回答指定模型的查询：
    /// 对应会话对模型选择器不可见、只能按模型显式查询的部署。
    by_target_only: bool,
}

impl WindowModel {
    /// 只声明上下文窗口：输入上限跟随窗口，输出上限由被测方按窗口比例兜底。
    pub fn new(context_window: u32) -> Self {
        Self {
            context_window,
            max_output_tokens: None,
            by_target_only: false,
        }
    }

    /// 同时声明输出上限：用于验证模型服务给出的三档上限被原样采用。
    pub fn with_output(context_window: u32, max_output_tokens: u32) -> Self {
        Self {
            context_window,
            max_output_tokens: Some(max_output_tokens),
            by_target_only: false,
        }
    }

    /// 同时声明输出上限，且只回答指定模型的查询。
    pub fn by_target(context_window: u32, max_output_tokens: u32) -> Self {
        Self {
            context_window,
            max_output_tokens: Some(max_output_tokens),
            by_target_only: true,
        }
    }
}

impl LlmRuntimeBinder for WindowModel {
    fn bind<'a>(
        &'a self,
        _: CallContext,
        _: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(self.clone()))
    }
}

impl LlmRuntimeApi for WindowModel {
    fn prepare_call(
        &self,
        _: Option<PrepareCallOptions>,
        _: Option<core_contracts::CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async { unreachable!("window queries never prepare a call") })
    }

    fn model_context_window(
        &self,
        target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            if self.by_target_only && target.is_none() {
                return Err(MODEL_UNAVAILABLE);
            }
            Ok(ModelContextWindow {
                model: model_a(),
                context_window: self.context_window,
                max_input_tokens: None,
                max_output_tokens: self.max_output_tokens,
            })
        })
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        unreachable!("window queries never register codecs")
    }
}

/// 挂载模型服务替身：只声明窗口。
pub async fn mount_window_model(root: &Context, window: u32) {
    mount(root, WindowModel::new(window)).await;
}

/// 挂载模型服务替身：同时声明窗口与输出上限。
pub async fn mount_window_model_with_output(root: &Context, window: u32, max_output: u32) {
    mount(root, WindowModel::with_output(window, max_output)).await;
}

/// 挂载只回答指定模型查询的模型服务替身。
pub async fn mount_window_model_by_target(root: &Context, window: u32, max_output: u32) {
    mount(root, WindowModel::by_target(window, max_output)).await;
}

/// 转录模型替身：所有会话都保存同一个模型选择。
struct FixedTranscriptModel(ModelRef);

impl TranscriptModelReader for FixedTranscriptModel {
    fn get<'a>(&'a self, _: &'a SessionId) -> TranscriptModelFuture<'a> {
        Box::pin(async move { Ok(Some(self.0.clone())) })
    }
}

/// 挂载转录模型替身：会话的转录里保存着 `model`。
pub async fn mount_transcript_model(root: &Context, model: ModelRef) {
    root.plugin(
        FunctionPlugin::new(
            "test.transcript-model",
            |run: PluginRunContext, service: Arc<TranscriptModelSelection>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        TranscriptModelSelection(Arc::new(FixedTranscriptModel(model))),
    )
    .await
    .unwrap();
}

/// 选模假件：会话在选择器里没有登记（`current` 报会话不存在），但能给出会话开新一轮时
/// 使用的初始模型。
struct InitialOnlySelection(ModelRef);

impl ModelSelectionBackend for InitialOnlySelection {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Err(ModelSelectionError::SessionNotFound)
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
        Ok(self.0.clone())
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.0.clone())
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(Some(self.0.clone()))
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
        Ok(self.0.clone())
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.0.clone())
    }
}

/// 挂载选模假件：所有会话都没有登记选择，初始模型是 `model`。
pub async fn mount_initial_model_selector(root: &Context, model: ModelRef) {
    root.plugin(
        FunctionPlugin::new(
            "test.initial-model-selector",
            |run: PluginRunContext, selector: Arc<ModelSelector>| async move {
                run.provide(selector)?;
                Ok::<_, ResourceError>(())
            },
        ),
        ModelSelector::new(InitialOnlySelection(model)),
    )
    .await
    .unwrap();
}

async fn mount(root: &Context, model: WindowModel) {
    root.plugin(
        FunctionPlugin::new(
            "test.window-model",
            move |run: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        LlmRuntimeService::new(model),
    )
    .await
    .unwrap();
}
