//! 记录请求的 `LlmRuntimeBinder` 假实现：端到端用例在真实 agentloop 里观察装配结果。
//!
//! 与 `fake_model`（v1 目录模型）不同，这里实现的是 v2 的 `LlmRuntimeService` 契约：
//! 每次分派把 `AdapterCall` 原样录下，再回一段固定文本，让运行正常收敛。

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};

use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_contracts::{CallContext, CancellationToken, ModelRouteScope};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::*;
use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};

/// 一次模型分派录下的请求。
pub type AdapterCallLog = Arc<Mutex<Vec<AdapterCall>>>;

/// 假模型：录下 `AdapterCall` 后回复固定文本。
#[derive(Clone)]
pub struct RecordingModel {
    calls: AdapterCallLog,
}

impl RecordingModel {
    pub fn new(calls: &AdapterCallLog) -> Self {
        Self {
            calls: Arc::clone(calls),
        }
    }
}

impl LlmRuntimeBinder for RecordingModel {
    fn bind<'a>(
        &'a self,
        _: CallContext,
        _: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(self.clone()))
    }
}

/// 一次分派的后端：只在 `stream` 里录请求并回一帧结束。
struct RecordingBackend {
    calls: AdapterCallLog,
}

impl PreparedCallBackend for RecordingBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.calls.lock().unwrap().push(input);
        stream::iter([Chunk::Finish(Ok(ModelReply {
            message_id: None,
            content: vec![ContentBlock::Text {
                text: "ok".into(),
                citations: None,
                cache_control: None,
            }],
            finish: StopReason::EndTurn,
            usage: ModelUsage::default(),
        }))])
        .boxed()
    }

    fn complete(&self, _: AdapterCall) -> PreparedCompletion<'_> {
        panic!("agentloop 必须消费模型流")
    }
}

impl LlmRuntimeApi for RecordingModel {
    fn prepare_call(
        &self,
        _: Option<PrepareCallOptions>,
        _: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            Ok(PreparedCall::new(
                ModelInfo {
                    model: ModelRef {
                        provider_id: Some("test".into()),
                        model_id: "test-model".into(),
                    },
                    capabilities: Default::default(),
                },
                RetryHint {
                    max_attempts: NonZeroU32::MIN,
                },
                None,
                RecordingBackend { calls },
            ))
        })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            Ok(ModelContextWindow {
                model: ModelRef {
                    provider_id: Some("test".into()),
                    model_id: "test-model".into(),
                },
                context_window: 200_000,
                max_input_tokens: Some(180_000),
                max_output_tokens: Some(20_000),
            })
        })
    }

    fn register_codec(
        &self,
        _: ProtocolProfile,
        _: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        unreachable!("假模型不注册编解码器")
    }
}

/// 把记录型模型发布为当前代次的 `LlmRuntimeService`。
pub async fn mount_recording_model(root: &Context, calls: &AdapterCallLog) {
    let service = LlmRuntimeService::new(RecordingModel::new(calls));
    root.plugin(
        FunctionPlugin::new(
            "test.recording-model",
            |run: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                run.provide(service)?;
                Ok::<_, cordis_plugin_sdk::ResourceError>(())
            },
        ),
        service,
    )
    .await
    .unwrap();
}
