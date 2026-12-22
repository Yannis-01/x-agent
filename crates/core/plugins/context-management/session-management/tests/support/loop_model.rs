//! 记录请求的 `LlmRuntimeBinder` 假实现：端到端用例在真实 agentloop 里观察装配结果。
//!
//! 与 `fake_model`（v1 目录模型）不同，这里实现的是 v2 的 `LlmRuntimeService` 契约：
//! 每次分派把 `AdapterCall` 原样录下，再回一段固定文本，让运行正常收敛。

use std::collections::VecDeque;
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

/// 假模型：录下 `AdapterCall` 后回复固定文本；带内容块时，先为每个内容块发布开始与完成分片。
#[derive(Clone)]
pub struct RecordingModel {
    calls: AdapterCallLog,
    /// 回复的内容块；为空时只发布结束分片。
    blocks: Arc<Vec<ContentBlock>>,
    /// 按调用顺序消费的脚本；为空时使用 `blocks`。
    script: Arc<Mutex<VecDeque<Vec<ContentBlock>>>>,
}

impl RecordingModel {
    pub fn new(calls: &AdapterCallLog) -> Self {
        Self {
            calls: Arc::clone(calls),
            blocks: Arc::default(),
            script: Arc::default(),
        }
    }

    /// 回复带完成分片的模型：运行时在完成分片到达时把每个内容块写入会话，
    /// 只收到结束分片的回复不会写入会话。
    pub fn with_blocks(calls: &AdapterCallLog, blocks: Vec<ContentBlock>) -> Self {
        Self {
            calls: Arc::clone(calls),
            blocks: Arc::new(blocks),
            script: Arc::default(),
        }
    }

    /// 按调用顺序回复不同内容块的模型：每次分派消费脚本里的一帧。
    pub fn with_script(calls: &AdapterCallLog, script: Vec<Vec<ContentBlock>>) -> Self {
        Self {
            calls: Arc::clone(calls),
            blocks: Arc::default(),
            script: Arc::new(Mutex::new(script.into())),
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

/// 一次分派的后端：在 `stream` 里录请求，再按内容块回分片，最后回一帧结束。
struct RecordingBackend {
    calls: AdapterCallLog,
    blocks: Arc<Vec<ContentBlock>>,
    script: Arc<Mutex<VecDeque<Vec<ContentBlock>>>>,
}

impl PreparedCallBackend for RecordingBackend {
    fn stream(&self, input: AdapterCall) -> ChunkStream {
        self.calls.lock().unwrap().push(input);
        let blocks = self
            .script
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pop_front()
            .unwrap_or_else(|| self.blocks.as_ref().clone());
        if blocks.is_empty() {
            // 不带分片的模型：回复只在结束分片里给出。
            return stream::iter([finish_chunk(reply_text())]).boxed();
        }
        let mut chunks = vec![Chunk::Start(BlockHeader {
            attempt_id: 1_u32,
            message_id: Some(REPLY_ID.to_owned()),
            model_request_id: None,
            generation: None,
            resolved_model_id: "test-model".to_owned(),
            resolved_model_name: None,
            logical_model_id: None,
            logical_model_name: None,
        })];
        for (block_index, block) in blocks.iter().enumerate() {
            chunks.push(Chunk::BlockCompleted {
                block_index: u32::try_from(block_index).unwrap_or(u32::MAX),
                block: block.clone(),
            });
        }
        chunks.push(finish_chunk(blocks));
        stream::iter(chunks).boxed()
    }

    fn complete(&self, _: AdapterCall) -> PreparedCompletion<'_> {
        panic!("agentloop 必须消费模型流")
    }
}

/// 假模型这次回复的标识，与响应开始分片里的消息标识相同。
const REPLY_ID: &str = "reply-1";

/// 假模型的回复：一段文本 `ok`。
fn reply_text() -> Vec<ContentBlock> {
    vec![ContentBlock::Text {
        text: "ok".into(),
        citations: None,
        cache_control: None,
    }]
}

/// 回复的结束分片：带上这次回复的全部内容块。
fn finish_chunk(content: Vec<ContentBlock>) -> Chunk {
    let tool = content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
    Chunk::Finish(Ok(ModelReply {
        message_id: None,
        content,
        finish: if tool {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        },
        usage: if tool {
            ModelUsage {
                input_tokens: 16,
                cached_input_tokens: 4,
                output_tokens: 3,
                ..Default::default()
            }
        } else {
            ModelUsage::default()
        },
    }))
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
                RecordingBackend {
                    calls,
                    blocks: Arc::clone(&self.blocks),
                    script: Arc::clone(&self.script),
                },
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

/// 把回复固定文本的记录型模型发布为当前代次的 `LlmRuntimeService`。
pub async fn mount_recording_model(root: &Context, calls: &AdapterCallLog) {
    mount_recording_model_with(root, RecordingModel::new(calls)).await;
}

/// 把回复一段文本并带完成分片的记录型模型发布为当前代次的 `LlmRuntimeService`。
pub async fn mount_block_model(root: &Context, calls: &AdapterCallLog) {
    mount_recording_model_with(root, RecordingModel::with_blocks(calls, reply_text())).await;
}

/// 把按调用顺序回复不同内容块的记录型模型发布为当前代次的 `LlmRuntimeService`。
pub async fn mount_scripted_model(
    root: &Context,
    calls: &AdapterCallLog,
    script: Vec<Vec<ContentBlock>>,
) {
    mount_recording_model_with(root, RecordingModel::with_script(calls, script)).await;
}

/// 把记录型模型发布为当前代次的 `LlmRuntimeService`。
async fn mount_recording_model_with(root: &Context, model: RecordingModel) {
    let service = LlmRuntimeService::new(model);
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
