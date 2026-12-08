//! 只声明窗口的模型服务替身：窗口查询走 `model_context_window`，不碰推理与编解码。
//!
//! 上下文与自动压缩的窗口上限以模型服务为准，测试用这里的最小替身验证「模型服务优先」
//! 以及「模型服务声明不全时的输入端兜底」。

use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext, ResourceError};
use core_contracts::{CallContext, ModelRef, ModelRouteScope};
use model_access_contracts::inference::{
    CodecHandle, CoreError, LlmRuntimeApi, ModelContextWindow, ModelTargetOptions,
    PrepareCallOptions, PreparedCall, ProtocolCodec, ProtocolProfile, RuntimeFuture,
};
use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};
use std::sync::Arc;

/// 模型服务替身：窗口与输出上限由构造参数决定，其余能力不支持。
#[derive(Clone)]
pub struct WindowModel {
    context_window: u32,
    max_output_tokens: Option<u32>,
}

impl WindowModel {
    /// 只声明上下文窗口：输入上限跟随窗口，输出上限由被测方按窗口比例兜底。
    pub fn new(context_window: u32) -> Self {
        Self {
            context_window,
            max_output_tokens: None,
        }
    }

    /// 同时声明输出上限：用于验证模型服务给出的三档上限被原样采用。
    pub fn with_output(context_window: u32, max_output_tokens: u32) -> Self {
        Self {
            context_window,
            max_output_tokens: Some(max_output_tokens),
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
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: ModelRef {
                    provider_id: "test".to_owned(),
                    model_id: "model-a".to_owned(),
                },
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
