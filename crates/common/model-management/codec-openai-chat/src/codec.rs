use crate::streaming::{UsageMode, decode_frames};
use agent_model_inference_support::{
    completed_block, missing_body, project_chunks, transport_failure, wire_frames,
};
use core_contracts::{ErrorCategory, ModelChunk, ProtocolFeatures};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, AttemptFailure, CallFailure, DecodeContext, EncodeContext,
    EncodedRequest, Frame, FrameStream, ProtocolCodec, ProtocolProfile, RawUpstreamError,
};
use tool_execution_contracts::services::TEXT_OPERATIONS;

pub const PATH: &str = "chat/completions";

/// The reasoning controls selected for the target Chat Completions endpoint.
pub enum ChatThinking<'a> {
    Unspecified,
    OpenAi(&'a str),
    DeepSeek {
        enabled: bool,
        effort: Option<&'a str>,
    },
    Qwen(bool),
}

pub struct OpenAiChatCodec {
    profile: ProtocolProfile,
    mode: UsageMode,
    reasoning_tags: bool,
}

impl OpenAiChatCodec {
    pub fn new(profile: ProtocolProfile, mode: UsageMode) -> Self {
        Self {
            profile,
            mode,
            reasoning_tags: false,
        }
    }

    /// Interpret leading reasoning tags only for models declaring this response format.
    pub fn with_reasoning_tags(mut self) -> Self {
        self.reasoning_tags = true;
        self
    }

    pub fn has_model_content(frame: &Frame) -> bool {
        crate::streaming::has_model_content(frame)
    }

    pub fn encode_with_thinking(
        call: &AdapterCall,
        context: &EncodeContext,
        thinking: ChatThinking<'_>,
    ) -> Result<EncodedRequest, CallFailure> {
        super::structured::encode(call, context, thinking)
    }

    /// Only replay text that the bound adapter can attribute to this session and model.
    pub fn encode_with_history(
        call: &AdapterCall,
        context: &EncodeContext,
        thinking: ChatThinking<'_>,
        verified: impl Fn(&str) -> bool,
    ) -> Result<EncodedRequest, CallFailure> {
        super::structured::encode_with_history(call, context, thinking, verified)
    }
}

impl ProtocolCodec for OpenAiChatCodec {
    fn profile(&self) -> &ProtocolProfile {
        &self.profile
    }

    fn protocol_features(&self) -> ProtocolFeatures {
        ProtocolFeatures {
            system_as_message: true,
            tool_choice: true,
            parallel_tool_calls: true,
            structured_outputs: true,
            usage_in_stream: true,
            streaming_same_endpoint: true,
            ..ProtocolFeatures::default()
        }
    }

    fn encode(
        &self,
        call: &AdapterCall,
        context: &EncodeContext,
    ) -> Result<EncodedRequest, CallFailure> {
        let thinking = context
            .controls
            .effort_value
            .as_ref()
            .map_or(ChatThinking::Unspecified, |effort| {
                ChatThinking::OpenAi(&effort.0)
            });
        Self::encode_with_thinking(call, context, thinking)
    }

    fn decode(&self, frames: FrameStream, context: &DecodeContext) -> AdapterChunkStream {
        let streaming = context.streaming;
        let signal = context.signal.clone();
        let mode = self.mode;
        let chunks = async_stream::stream! {
            let mut source = wire_frames(frames);
            if streaming {
                let mut chunks = decode_frames(source, &TEXT_OPERATIONS, mode, || {
                    if signal.is_cancelled() { Err(ErrorCategory::Cancelled) } else { Ok(()) }
                });
                while let Some(chunk) = chunks.next().await {
                    if signal.is_cancelled() {
                        yield ModelChunk::Finish(Err(ErrorCategory::Cancelled.into()));
                        break;
                    }
                    yield chunk;
                }
            } else {
                let data = match source.next().await {
                    Some(Ok(frame)) => frame.data,
                    Some(Err(error)) => {
                        yield ModelChunk::Finish(Err(error));
                        return;
                    }
                    None => {
                        yield ModelChunk::Finish(Err(missing_body()));
                        return;
                    }
                };
                let reply = crate::decode(&data, &TEXT_OPERATIONS);
                if let Ok(reply) = &reply {
                    yield completed_block(reply);
                }
                yield ModelChunk::Finish(reply);
            }
        };
        project_chunks(Box::pin(chunks), context.header.clone())
    }

    fn decode_structured(
        &self,
        frames: FrameStream,
        context: &DecodeContext,
    ) -> AdapterChunkStream {
        super::structured::decode(frames, context, self.mode, self.reasoning_tags)
    }

    fn normalize_error(&self, raw: RawUpstreamError) -> AttemptFailure {
        transport_failure(raw)
    }
}
