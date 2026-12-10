//! 旁路提问测试用的 v2 模型假件：录下 `AdapterCall` 与生成控制项，再按脚本回一个终态。
//!
//! 与 `loop_model`（给 agentloop 用、只回固定文本）不同，这里的终态、用量与录制内容都可配置：
//! 旁路提问要断言「无文本 → 无回复」「工具块 → 改述提示」「失败 → api-error」、用量四字段映射，
//! 以及「不写共享缓存 / 单次尝试 / 无工具」这三条控制项。

use std::sync::{Arc, Mutex};

use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext, ResourceError};
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, ModelRef, ModelRouteScope, ModelUsage,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::*;
use model_access_contracts::{LlmRuntimeBinder, LlmRuntimeService};

/// 假模型的一次调用记录：请求载荷与准备阶段的控制项。
#[derive(Clone, Default)]
pub struct BtwRecorder {
    calls: Arc<Mutex<Vec<AdapterCall>>>,
    controls: Arc<Mutex<Vec<Option<CallControls>>>>,
}

impl BtwRecorder {
    /// 录下的请求载荷，按分发顺序。
    pub fn calls(&self) -> Vec<AdapterCall> {
        self.calls.lock().unwrap().clone()
    }

    /// 录下的生成控制项，按准备顺序。
    pub fn controls(&self) -> Vec<Option<CallControls>> {
        self.controls.lock().unwrap().clone()
    }
}

/// 假模型的终态脚本。
#[derive(Clone, Debug)]
pub enum BtwScript {
    /// 成功终态：给定内容块与用量。
    Reply {
        content: Vec<ContentBlock>,
        usage: ModelUsage,
    },
    /// 失败终态：给定错误类别。
    Failure(ErrorCategory),
}

impl BtwScript {
    /// 一段文本 + 默认用量。
    pub fn text(text: &str) -> Self {
        Self::text_with_usage(text, ModelUsage::default())
    }

    /// 一段文本 + 指定用量。
    pub fn text_with_usage(text: &str, usage: ModelUsage) -> Self {
        Self::Reply {
            content: vec![ContentBlock::Text {
                text: text.to_owned(),
                citations: None,
                cache_control: None,
            }],
            usage,
        }
    }

    /// 只有思考块、没有正文的终态（「无回复」路径）。
    pub fn thinking_only() -> Self {
        Self::Reply {
            content: vec![ContentBlock::Thinking {
                thinking: "想一下".to_owned(),
                signature: None,
            }],
            usage: ModelUsage::default(),
        }
    }

    /// 模型试图调工具的终态。
    pub fn tool_call(name: &str) -> Self {
        Self::Reply {
            content: vec![ContentBlock::ToolUse {
                id: format!("call-{name}"),
                name: name.to_owned(),
                input: serde_json::json!({"path": "/tmp/x"}),
                caller: None,
                cache_control: None,
            }],
            usage: ModelUsage::default(),
        }
    }
}

/// 假模型：录下请求后按脚本回终态。
#[derive(Clone)]
pub struct BtwModel {
    script: BtwScript,
    recorder: BtwRecorder,
}

impl BtwModel {
    /// 用脚本构造，并把调用记录写进 `recorder`。
    pub fn new(script: BtwScript, recorder: &BtwRecorder) -> Self {
        Self {
            script,
            recorder: recorder.clone(),
        }
    }
}

impl LlmRuntimeBinder for BtwModel {
    fn bind<'a>(
        &'a self,
        _: CallContext,
        _: Option<&'a ModelRouteScope>,
    ) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError> {
        Ok(Box::new(self.clone()))
    }
}

/// 一次分发的后端：录请求并回脚本终态。
struct BtwBackend {
    script: BtwScript,
    recorder: BtwRecorder,
}

impl PreparedCallBackend for BtwBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.recorder.calls.lock().unwrap().push(input);
        let terminal = match &self.script {
            BtwScript::Reply { content, usage } => Ok(ModelReply {
                message_id: Some("reply-1".to_owned()),
                content: content.clone(),
                usage: *usage,
                finish: StopReason::EndTurn,
            }),
            BtwScript::Failure(category) => Err(CallFailure::from(*category)),
        };
        stream::iter([Chunk::Finish(terminal)]).boxed()
    }

    fn complete(&self, _: AdapterCall) -> PreparedCompletion<'_> {
        // 旁路必须消费流（与 agentloop 同口径）：走 `complete` 就是口径错误，直接报失败暴露它。
        Box::pin(async { Err(CallFailure::from(ErrorCategory::Internal)) })
    }
}

impl LlmRuntimeApi for BtwModel {
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        _: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        self.recorder
            .controls
            .lock()
            .unwrap()
            .push(options.and_then(|options| options.controls));
        let backend = BtwBackend {
            script: self.script.clone(),
            recorder: self.recorder.clone(),
        };
        Box::pin(async move {
            Ok(PreparedCall::new(
                ModelInfo {
                    model: ModelRef {
                        provider_id: Some("test".to_owned()),
                        model_id: "test-model".to_owned(),
                    },
                    capabilities: ModelCapabilities::default(),
                },
                RetryHint {
                    max_attempts: std::num::NonZeroU32::MIN,
                },
                None,
                backend,
            ))
        })
    }

    fn model_context_window(
        &self,
        _: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async {
            Ok(ModelContextWindow {
                model: ModelRef {
                    provider_id: Some("test".to_owned()),
                    model_id: "test-model".to_owned(),
                },
                context_window: 200_000,
                max_input_tokens: None,
                max_output_tokens: None,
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

/// 把假模型发布为当前代次的 `LlmRuntimeService`。
pub async fn mount_btw_model(root: &Context, model: BtwModel) {
    root.plugin(
        FunctionPlugin::new(
            "test.btw-model",
            |run: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        LlmRuntimeService::new(model),
    )
    .await
    .unwrap();
}
