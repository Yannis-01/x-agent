use crate::{ToolSet, decode, decode_frames, encode};
use agent_model_inference_support::{
    WireCallInput, json_post, missing_body, transport_failure, wire_frames,
};
use core_contracts::{ErrorCategory, ProtocolFeatures};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterCall, AdapterChunkStream, AttemptFailure, CallFailure, Chunk, DecodeContext,
    EncodeContext, EncodedRequest, Frame, FrameStream, ProtocolCodec, ProtocolProfile,
    RawUpstreamError,
};
use tool_execution_contracts::services::{TEXT_OPERATIONS, TextToolCatalog};

pub const PATH: &str = "responses";

pub struct OpenAiResponsesCodec {
    profile: ProtocolProfile,
    tools: ToolSet,
}

impl OpenAiResponsesCodec {
    pub fn new(profile: ProtocolProfile) -> Self {
        Self {
            profile,
            tools: ToolSet::Fixed(TEXT_OPERATIONS.to_vec()),
        }
    }

    /// Bind the allowlist to this request. The registry codec is shared by unrelated sessions.
    pub fn for_call(profile: ProtocolProfile, call: &AdapterCall) -> Self {
        Self {
            profile,
            tools: ToolSet::Declared(call.tools.iter().map(|tool| tool.name.clone()).collect()),
        }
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
        if context.controls.stop.is_some() {
            return Err(ErrorCategory::Validation.into());
        }
        if matches!(self.tools, ToolSet::Declared(_)) {
            return crate::structured::encode(call, context).map_err(Into::into);
        }
        let input = WireCallInput::from_call(call, context)?;
        let body = encode(
            &input.request(),
            &context.model,
            &input.tools,
            &TextToolCatalog::default(),
            input.streaming,
            input.controls.clone(),
            Some((call, &context.controls)),
        )?;
        Ok(json_post(PATH, body, input.streaming))
    }

    fn decode(&self, frames: FrameStream, context: &DecodeContext) -> AdapterChunkStream {
        let streaming = context.streaming;
        let signal = context.signal.clone();
        let header = context.header.clone();
        let legacy = matches!(self.tools, ToolSet::Fixed(_));
        let tools = self.tools.clone();
        Box::pin(async_stream::stream! {
            let mut source = wire_frames(frames);
            if streaming {
                let chunks = decode_frames(source, tools, header);
                futures_util::pin_mut!(chunks);
                while let Some(chunk) = chunks.next().await {
                    if signal.is_cancelled() {
                        yield Ok(Chunk::Finish(Err(ErrorCategory::Cancelled.into())));
                        return;
                    }
                    yield Ok(chunk);
                }
                return;
            }
            let result = match source.next().await {
                Some(Ok(frame)) => decode(&frame.data, &tools, header),
                Some(Err(err)) => Err(err),
                None => Err(missing_body()),
            };
            if signal.is_cancelled() {
                yield Ok(Chunk::Finish(Err(ErrorCategory::Cancelled.into())));
                return;
            }
            match result {
                Err(err) => yield Ok(Chunk::Finish(Err(err.into()))),
                Ok((chunks, reply)) => {
                    for chunk in chunks {
                        if signal.is_cancelled() {
                            yield Ok(Chunk::Finish(Err(ErrorCategory::Cancelled.into())));
                            return;
                        }
                        // A complete JSON response has no deltas. Kernel callers
                        // historically receive the completed block without a header.
                        if !matches!(chunk, Chunk::TextDelta { .. } | Chunk::ReasoningDelta { .. })
                            && !(legacy && matches!(chunk, Chunk::Start(_)))
                        {
                            yield Ok(chunk);
                        }
                    }
                    yield Ok(Chunk::Finish(Ok(reply)));
                }
            }
        })
    }

    fn normalize_error(&self, raw: RawUpstreamError) -> AttemptFailure {
        transport_failure(raw)
    }
}
