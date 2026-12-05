use crate::{
    ChatOptions, encode_with_schemas,
    streaming::{UsageMode, decode_frames},
};
use core_contracts::{ErrorCategory, ModelChunk, ProtocolFeatures};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, AttemptFailure, CallFailure, DecodeContext, EncodeContext,
    EncodedRequest, Frame, FrameStream, ProtocolCodec, ProtocolProfile, RawUpstreamError,
};
use model_inference_support::{
    WireCallInput, completed_block, json_post, missing_body, project_chunks, transport_failure,
    wire_frames,
};
use tool_execution_contracts::services::{TEXT_OPERATIONS, TextToolCatalog};

pub const PATH: &str = "chat/completions";

pub struct OpenAiChatCodec {
    profile: ProtocolProfile,
    mode: UsageMode,
}

impl OpenAiChatCodec {
    pub fn new(profile: ProtocolProfile, mode: UsageMode) -> Self {
        Self { profile, mode }
    }

    pub fn has_model_content(frame: &Frame) -> bool {
        crate::streaming::has_model_content(frame)
    }
}

impl ProtocolCodec for OpenAiChatCodec {
    fn profile(&self) -> &ProtocolProfile {
        &self.profile
    }

    fn protocol_features(&self) -> ProtocolFeatures {
        ProtocolFeatures {
            system_as_message: true,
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
        if super::structured::has_custom_tools(call) {
            return super::structured::encode(call, context);
        }
        let input = WireCallInput::from_call(call, context)?;
        let body = encode_with_schemas(
            &input.request(),
            ChatOptions {
                model: &context.model,
                tools: &input.tools,
                streaming: input.streaming,
                tool_catalog: &TextToolCatalog::default(),
                controls: input.controls.clone(),
            },
            Some(&call.tools),
            context.controls.stop.as_deref(),
        )?;
        Ok(json_post(PATH, body, input.streaming))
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
        super::structured::decode(frames, context)
    }

    fn normalize_error(&self, raw: RawUpstreamError) -> AttemptFailure {
        transport_failure(raw)
    }
}
