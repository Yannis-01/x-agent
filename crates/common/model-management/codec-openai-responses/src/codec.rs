use crate::{decode, decode_frames, encode};
use agent_model_inference_support::{
    WireCallInput, completed_block, json_post, missing_body, project_chunks, transport_failure,
    wire_frames,
};
use core_contracts::{ErrorCategory, ModelChunk, ProtocolFeatures};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, AttemptFailure, CallFailure, DecodeContext, EncodeContext,
    EncodedRequest, Frame, FrameStream, ProtocolCodec, ProtocolProfile, RawUpstreamError,
};
use tool_execution_contracts::services::{TEXT_OPERATIONS, TextToolCatalog};

pub const PATH: &str = "responses";

pub struct OpenAiResponsesCodec {
    profile: ProtocolProfile,
}

impl OpenAiResponsesCodec {
    pub fn new(profile: ProtocolProfile) -> Self {
        Self { profile }
    }

    pub fn has_model_content(frame: &Frame) -> bool {
        crate::has_model_content(frame)
    }
}

impl ProtocolCodec for OpenAiResponsesCodec {
    fn profile(&self) -> &ProtocolProfile {
        &self.profile
    }

    fn protocol_features(&self) -> ProtocolFeatures {
        ProtocolFeatures {
            block_stop_events: true,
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
        if context.controls.stop.is_some() {
            return Err(ErrorCategory::Validation.into());
        }
        let input = WireCallInput::from_call(call, context)?;
        let body = encode(
            &input.request(),
            &context.model,
            &input.tools,
            &TextToolCatalog::default(),
            input.streaming,
            input.controls.clone(),
            Some(&call.tools),
        )?;
        Ok(json_post(PATH, body, input.streaming))
    }

    fn decode(&self, frames: FrameStream, context: &DecodeContext) -> AdapterChunkStream {
        let streaming = context.streaming;
        let signal = context.signal.clone();
        let chunks = async_stream::stream! {
            let mut source = wire_frames(frames);
            if streaming {
                let mut chunks = decode_frames(source, &TEXT_OPERATIONS);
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
                let reply = decode(&data, &TEXT_OPERATIONS);
                if let Ok(reply) = &reply {
                    yield completed_block(reply);
                }
                yield ModelChunk::Finish(reply);
            }
        };
        project_chunks(Box::pin(chunks), context.header.clone())
    }

    fn normalize_error(&self, raw: RawUpstreamError) -> AttemptFailure {
        transport_failure(raw)
    }
}
