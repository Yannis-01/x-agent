//! OpenAI Responses 的单次请求编码和流式/普通响应归一。

use agent_model_inference_support::{
    UpstreamError, WireFrames, WireModelControls, protocol_failure, tools::WireCall,
};
mod codec;
use bytes::Bytes;
pub use codec::{OpenAiResponsesCodec, PATH};
use core_contracts::{
    ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelChunk, ModelChunkStream,
    ModelContentBlock, ModelFailure, ModelFailureDetail, ModelReply, ModelStreamHeader, ModelUsage,
    TextOperation, TextToolFeedback,
};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tool_execution_contracts::services::{TextToolCatalog, text_tool_name};

const MAX_STREAM_TEXT_BYTES: usize = 1024 * 1024;

fn encode(
    request: &KernelModelRequest<'_>,
    model: &str,
    enabled_tools: &[TextOperation],
    tool_catalog: &TextToolCatalog,
    streaming: bool,
    controls: WireModelControls,
    schemas: Option<&[model_access_contracts::inference::ToolSchema]>,
) -> Result<Bytes, ErrorCategory> {
    if request.remaining_tokens == 0 {
        return Err(ErrorCategory::ResourceExhausted);
    }
    let mut instructions = Vec::new();
    let mut input = Vec::new();
    let mut expected_feedback = None;
    for message in request.messages {
        if let Some(expected) = expected_feedback
            && !matches!(message, KernelMessage::ToolResult { call_id, .. } if call_id == expected)
        {
            return Err(ErrorCategory::Validation);
        }
        let item = match message {
            KernelMessage::System(text) if input.is_empty() => {
                instructions.push(text.as_str());
                continue;
            }
            // 把中途系统消息移到 instructions 会改变其相对顺序。
            KernelMessage::System(_) => return Err(ErrorCategory::Validation),
            KernelMessage::User(text) | KernelMessage::RetrievedContext(text) => {
                json!({ "role": "user", "content": text })
            }
            KernelMessage::Assistant(text) => json!({ "role": "assistant", "content": text }),
            KernelMessage::ToolCall(call) => {
                let wire = WireCall::encode(call, enabled_tools)?;
                expected_feedback = Some(&call.call_id);
                json!({
                    "type": "function_call",
                    "call_id": call.call_id,
                    "name": text_tool_name(call.operation),
                    "arguments": wire.arguments(),
                })
            }
            KernelMessage::ToolResult { call_id, feedback }
                if expected_feedback.take().is_some() =>
            {
                let output = match feedback {
                    TextToolFeedback::Completed(text) => text.as_str(),
                    TextToolFeedback::Denied => "Tool request denied.",
                };
                json!({ "type": "function_call_output", "call_id": call_id, "output": output })
            }
            KernelMessage::ToolResult { .. } => return Err(ErrorCategory::Validation),
        };
        input.push(item);
    }
    if input.is_empty() || expected_feedback.is_some() {
        return Err(ErrorCategory::Validation);
    }
    let mut payload = json!({
        "model": model,
        "input": input,
        "stream": streaming,
        "store": false,
    });
    let output_tokens = controls
        .output_tokens
        .or((request.remaining_tokens != u64::MAX).then_some(request.remaining_tokens));
    if let Some(tokens) = output_tokens {
        payload["max_output_tokens"] = tokens.into();
    }
    if let Some(value) = controls.temperature {
        payload["temperature"] = value.into();
    }
    if let Some(value) = controls.top_p {
        payload["top_p"] = value.into();
    }
    let effort = controls
        .reasoning_effort
        .as_deref()
        .or((controls.enable_thinking == Some(false)).then_some("none"));
    if let Some(effort) = effort {
        payload["reasoning"] = json!({ "effort": effort });
    }
    if !instructions.is_empty() {
        payload["instructions"] = instructions.join("\n\n").into();
    }
    if !enabled_tools.is_empty() {
        let tools: Vec<Value> = schemas.map_or_else(
            || {
                enabled_tools
                    .iter()
                    .copied()
                    .map(|operation| {
                        let definition = tool_catalog.definition(operation);
                        json!({
                            "type": "function",
                            "name": definition.name,
                            "description": definition.description,
                            "parameters": tool_catalog.input_schema(),
                            "strict": true,
                        })
                    })
                    .collect()
            },
            |schemas| {
                schemas
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema,
                            "strict": tool.strict.unwrap_or(true),
                        })
                    })
                    .collect()
            },
        );
        payload["tools"] = tools.into();
        payload["parallel_tool_calls"] = false.into();
    }
    let encoded = serde_json::to_vec(&payload).map_err(|_| ErrorCategory::Internal)?;
    agent_model_inference_support::observation::record_model_request(
        model,
        streaming,
        effort.map(|effort| effort != "none"),
    );
    Ok(encoded.into())
}

#[derive(Deserialize)]
struct Response {
    id: Option<String>,
    model: Option<String>,
    status: ResponseStatus,
    #[serde(default)]
    output: Vec<OutputItem>,
    usage: Option<Usage>,
    error: Option<UpstreamError>,
    incomplete_details: Option<IncompleteDetails>,
}

#[derive(Deserialize)]
struct Header {
    id: Option<String>,
    model: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ResponseStatus {
    Completed,
    Incomplete,
    Failed,
    Cancelled,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct IncompleteDetails {
    reason: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OutputItem {
    Message {
        id: String,
        role: String,
        content: Vec<OutputContent>,
    },
    FunctionCall {
        id: String,
        call_id: String,
        name: String,
        arguments: String,
        status: Option<ResponseStatus>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum OutputContent {
    OutputText {
        text: String,
    },
    Refusal {
        refusal: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: Option<u64>,
    input_tokens_details: Option<InputTokenDetails>,
    cache_creation_input_tokens: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct InputTokenDetails {
    cached_tokens: Option<u64>,
}

impl Usage {
    fn receipt(&self) -> Result<ModelUsage, ErrorCategory> {
        let total = self
            .input_tokens
            .checked_add(self.output_tokens)
            .ok_or(ErrorCategory::Validation)?;
        let cached = self
            .input_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or(0);
        if self.total_tokens.is_some_and(|reported| reported != total) || cached > self.input_tokens
        {
            return Err(ErrorCategory::Validation);
        }
        agent_model_inference_support::observation::record_model_cache_creation(
            self.cache_creation_input_tokens
                .as_ref()
                .and_then(serde_json::Value::as_u64),
        );
        // 内核的兼容用量契约将缓存输入作为输入总量的子集。
        Ok(ModelUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_input_tokens: cached,
            cost_micros: 0,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.created")]
    Created { response: Header },
    #[serde(
        rename = "response.output_text.delta",
        alias = "response.refusal.delta"
    )]
    TextDelta {
        output_index: u32,
        content_index: u32,
        item_id: String,
        delta: String,
    },
    #[serde(rename = "response.output_text.done", alias = "response.refusal.done")]
    TextDone {
        output_index: u32,
        content_index: u32,
        item_id: String,
        #[serde(alias = "refusal")]
        text: String,
    },
    #[serde(rename = "response.function_call_arguments.delta")]
    FunctionDelta {
        output_index: u32,
        item_id: String,
        delta: String,
    },
    #[serde(rename = "response.function_call_arguments.done")]
    FunctionDone {
        output_index: u32,
        item_id: String,
        arguments: String,
    },
    #[serde(rename = "response.completed")]
    Completed { response: Response },
    #[serde(rename = "response.incomplete")]
    Incomplete { response: Response },
    #[serde(rename = "response.failed")]
    Failed { response: Response },
    #[serde(rename = "error")]
    Error {
        error: Option<UpstreamError>,
        #[serde(flatten)]
        fields: UpstreamError,
    },
    #[serde(other)]
    Other,
}

impl Event {
    fn has_model_content(&self) -> bool {
        match self {
            Self::TextDelta { delta, .. } | Self::FunctionDelta { delta, .. } => !delta.is_empty(),
            Self::TextDone { text, .. } => !text.is_empty(),
            Self::FunctionDone { arguments, .. } => !arguments.is_empty(),
            _ => false,
        }
    }
}

#[derive(Default)]
struct Assembly {
    header_sent: bool,
    response_id: Option<String>,
    texts: BTreeMap<(u32, u32), SeenBlock>,
    calls: BTreeMap<u32, SeenBlock>,
    next_block: u32,
    seen_bytes: usize,
}

struct SeenBlock {
    index: u32,
    item_id: String,
    fragments: String,
    done: Option<String>,
}

impl SeenBlock {
    fn matches(&self, item_id: &str, snapshot: &str) -> bool {
        self.item_id == item_id
            && snapshot.starts_with(&self.fragments)
            && self.done.as_deref().is_none_or(|done| done == snapshot)
    }
}

impl Assembly {
    fn header(&mut self, header: Header) -> Option<ModelChunk> {
        if self.header_sent {
            return None;
        }
        self.header_sent = true;
        self.response_id = header.id.clone();
        Some(ModelChunk::Start(ModelStreamHeader {
            message_id: header.id,
            model_id: header.model,
        }))
    }

    fn text_block(&mut self, key: (u32, u32), item_id: String) -> &mut SeenBlock {
        self.texts.entry(key).or_insert_with(|| {
            let index = self.next_block;
            self.next_block += 1;
            SeenBlock {
                index,
                item_id,
                fragments: String::new(),
                done: None,
            }
        })
    }

    fn call_block(&mut self, key: u32, item_id: String) -> &mut SeenBlock {
        self.calls.entry(key).or_insert_with(|| {
            let index = self.next_block;
            self.next_block += 1;
            SeenBlock {
                index,
                item_id,
                fragments: String::new(),
                done: None,
            }
        })
    }

    fn budget_fragment(&mut self, bytes: usize) -> Result<(), ErrorCategory> {
        self.seen_bytes = self.seen_bytes.saturating_add(bytes);
        if self.seen_bytes > MAX_STREAM_TEXT_BYTES {
            return Err(ErrorCategory::ResourceExhausted);
        }
        Ok(())
    }

    fn accept(&mut self, event: Event) -> Result<Vec<ModelChunk>, ErrorCategory> {
        let output = match event {
            Event::Created { response } => self.header(response).into_iter().collect(),
            Event::TextDelta {
                output_index,
                content_index,
                item_id,
                delta,
            } => {
                self.budget_fragment(delta.len())?;
                let mut chunks: Vec<_> = self
                    .header(Header {
                        id: None,
                        model: None,
                    })
                    .into_iter()
                    .collect();
                let block = self.text_block((output_index, content_index), item_id.clone());
                append_fragment(block, &item_id, &delta)?;
                if !delta.is_empty() {
                    chunks.push(ModelChunk::TextDelta {
                        block_index: block.index,
                        text: delta,
                    });
                }
                chunks
            }
            Event::TextDone {
                output_index,
                content_index,
                item_id,
                text,
            } => {
                self.budget_fragment(text.len())?;
                let block = self.text_block((output_index, content_index), item_id.clone());
                finish_fragment(block, &item_id, text)?;
                Vec::new()
            }
            Event::FunctionDelta {
                output_index,
                item_id,
                delta,
            } => {
                self.budget_fragment(delta.len())?;
                let block = self.call_block(output_index, item_id.clone());
                append_fragment(block, &item_id, &delta)?;
                Vec::new()
            }
            Event::FunctionDone {
                output_index,
                item_id,
                arguments,
            } => {
                self.budget_fragment(arguments.len())?;
                let block = self.call_block(output_index, item_id.clone());
                finish_fragment(block, &item_id, arguments)?;
                Vec::new()
            }
            Event::Other => Vec::new(),
            _ => return Err(ErrorCategory::Internal),
        };
        Ok(output)
    }

    fn terminal(
        &mut self,
        response: Response,
        enabled_tools: &[TextOperation],
    ) -> Result<(Vec<ModelChunk>, ModelReply), ModelFailure> {
        if self
            .response_id
            .as_ref()
            .is_some_and(|id| Some(id) != response.id.as_ref())
        {
            return Err(protocol_failure(ErrorCategory::Validation));
        }
        let usage = response
            .usage
            .as_ref()
            .map(Usage::receipt)
            .transpose()
            .map_err(protocol_failure)?;
        let incomplete = match response.status {
            ResponseStatus::Completed if response.error.is_none() => {
                agent_model_inference_support::observation::record_model_stop("completed");
                false
            }
            ResponseStatus::Incomplete if response.error.is_none() => {
                match response
                    .incomplete_details
                    .as_ref()
                    .map(|details| details.reason.as_str())
                {
                    Some("max_output_tokens") => {
                        agent_model_inference_support::observation::record_model_stop(
                            "max_output_tokens",
                        );
                        true
                    }
                    Some("content_filter") => {
                        agent_model_inference_support::observation::record_model_stop(
                            "content_filter",
                        );
                        return Err(
                            ModelFailure::from(ErrorCategory::PermissionDenied).with_usage(usage)
                        );
                    }
                    _ => {
                        return Err(ModelFailure::from_detail(ModelFailureDetail::Protocol)
                            .with_usage(usage));
                    }
                }
            }
            ResponseStatus::Failed | ResponseStatus::Completed | ResponseStatus::Incomplete => {
                let failure = response.error.as_ref().map_or_else(
                    || UpstreamError::default().embedded_failure(),
                    UpstreamError::embedded_failure,
                );
                return Err(failure.with_usage(usage));
            }
            ResponseStatus::Cancelled => {
                return Err(ModelFailure::from(ErrorCategory::Cancelled).with_usage(usage));
            }
            ResponseStatus::Other => return Err(protocol_failure(ErrorCategory::Validation)),
        };
        let usage = usage.ok_or_else(|| protocol_failure(ErrorCategory::Validation))?;
        let failure = |category| protocol_failure(category).with_usage(Some(usage));
        let mut chunks: Vec<_> = self
            .header(Header {
                id: response.id,
                model: response.model,
            })
            .into_iter()
            .collect();
        let mut final_text = String::new();
        let mut tool_call = None;
        for (output_index, item) in response.output.into_iter().enumerate() {
            match item {
                OutputItem::Message { id, role, content } => {
                    if role != "assistant" {
                        return Err(failure(ErrorCategory::Validation));
                    }
                    for (content_index, content) in content.into_iter().enumerate() {
                        let text = match content {
                            OutputContent::OutputText { text }
                            | OutputContent::Refusal { refusal: text } => text,
                            OutputContent::Other => continue,
                        };
                        let key = (output_index as u32, content_index as u32);
                        let block = self.text_block(key, id.clone());
                        if !block.matches(&id, &text) {
                            return Err(failure(ErrorCategory::Validation));
                        }
                        let suffix = text[block.fragments.len()..].to_owned();
                        if !suffix.is_empty() {
                            chunks.push(ModelChunk::TextDelta {
                                block_index: block.index,
                                text: suffix,
                            });
                        }
                        final_text.push_str(&text);
                        chunks.push(ModelChunk::BlockCompleted {
                            block_index: block.index,
                            block: ModelContentBlock::Text { text },
                            validated_usage: Some(usage),
                        });
                        self.texts.remove(&key);
                    }
                }
                OutputItem::FunctionCall {
                    id,
                    call_id,
                    name,
                    arguments,
                    status,
                } => {
                    let key = output_index as u32;
                    let block = self.call_block(key, id.clone());
                    if !block.matches(&id, &arguments) {
                        return Err(failure(ErrorCategory::Validation));
                    }
                    // 只有明确成功终态的完整工具才可执行。截断时保留文字。
                    if !incomplete {
                        if status.is_some_and(|status| status != ResponseStatus::Completed)
                            || tool_call.is_some()
                        {
                            return Err(failure(ErrorCategory::Validation));
                        }
                        let call =
                            WireCall::from_fragments(call_id, "function".into(), name, arguments)
                                .decode(enabled_tools)
                                .map_err(failure)?;
                        chunks.push(ModelChunk::BlockCompleted {
                            block_index: block.index,
                            block: ModelContentBlock::ToolUse {
                                id: call.call_id.clone(),
                                name: text_tool_name(call.operation).into(),
                                input: json!({ "text": call.text }),
                            },
                            validated_usage: Some(usage),
                        });
                        tool_call = Some(call);
                    }
                    self.calls.remove(&key);
                }
                OutputItem::Other => {}
            }
        }
        if !self.texts.is_empty() || (!incomplete && !self.calls.is_empty()) {
            return Err(failure(ErrorCategory::Validation));
        }
        let action = match tool_call {
            Some(call) if final_text.is_empty() => ModelAction::TextTool(call),
            None if !final_text.is_empty() => ModelAction::Final(final_text),
            None if incomplete => return Err(failure(ErrorCategory::ResourceExhausted)),
            _ => return Err(failure(ErrorCategory::Validation)),
        };
        Ok((chunks, ModelReply { action, usage }))
    }
}

fn append_fragment(block: &mut SeenBlock, item_id: &str, delta: &str) -> Result<(), ErrorCategory> {
    if block.item_id != item_id || block.done.is_some() {
        return Err(ErrorCategory::Validation);
    }
    block.fragments.push_str(delta);
    Ok(())
}

fn finish_fragment(
    block: &mut SeenBlock,
    item_id: &str,
    text: String,
) -> Result<(), ErrorCategory> {
    if !block.matches(item_id, &text) {
        return Err(ErrorCategory::Validation);
    }
    block.done = Some(text);
    Ok(())
}

fn decode(body: &[u8], enabled_tools: &[TextOperation]) -> Result<ModelReply, ModelFailure> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Outcome {
        Response(Response),
        Error { error: UpstreamError },
    }
    let response = match serde_json::from_slice(body)
        .map_err(|_| protocol_failure(ErrorCategory::Validation))?
    {
        Outcome::Response(response) => response,
        Outcome::Error { error } => return Err(error.embedded_failure()),
    };
    Assembly::default()
        .terminal(response, enabled_tools)
        .map(|(_, reply)| reply)
}

pub(crate) fn has_model_content(frame: &model_access_contracts::inference::Frame) -> bool {
    serde_json::from_slice::<Event>(&frame.data).is_ok_and(|event| event.has_model_content())
}

fn decode_frames<'a>(
    frames: WireFrames<'a>,
    enabled_tools: &'a [TextOperation],
) -> ModelChunkStream<'a> {
    let state = (frames, Assembly::default());
    Box::pin(
        stream::unfold(Some(state), move |state| async move {
            let (mut frames, mut assembly) = state?;
            loop {
                let event = frames.next().await.transpose().and_then(|frame| {
                    frame
                        .map(|frame| {
                            if frame.event.as_deref() == Some("error") {
                                let error =
                                    UpstreamError::from_body(&frame.data).unwrap_or_default();
                                return Err(error.embedded_failure());
                            }
                            serde_json::from_slice(&frame.data)
                                .map_err(|_| protocol_failure(ErrorCategory::Validation))
                        })
                        .transpose()
                });
                let terminal = match event {
                    Ok(Some(Event::Completed { response }))
                        if response.status == ResponseStatus::Completed =>
                    {
                        assembly.terminal(response, enabled_tools)
                    }
                    Ok(Some(Event::Incomplete { response }))
                        if response.status == ResponseStatus::Incomplete =>
                    {
                        assembly.terminal(response, enabled_tools)
                    }
                    Ok(Some(Event::Failed { response }))
                        if response.status == ResponseStatus::Failed =>
                    {
                        assembly.terminal(response, enabled_tools)
                    }
                    Ok(Some(
                        Event::Completed { .. } | Event::Incomplete { .. } | Event::Failed { .. },
                    )) => Err(protocol_failure(ErrorCategory::Validation)),
                    Ok(Some(Event::Error { error, fields })) => {
                        Err(error.unwrap_or(fields).embedded_failure())
                    }
                    Ok(Some(event)) => match assembly.accept(event) {
                        Ok(chunks) if chunks.is_empty() => continue,
                        Ok(chunks) => return Some((chunks, Some((frames, assembly)))),
                        Err(error) => Err(protocol_failure(error)),
                    },
                    Ok(None) => Err(ModelFailure::from_detail(ModelFailureDetail::Truncated)),
                    Err(error) => Err(error),
                };
                let (mut events, finish) = match terminal {
                    Ok((events, reply)) => (events, Ok(reply)),
                    Err(error) => (Vec::new(), Err(error)),
                };
                events.push(ModelChunk::Finish(finish));
                return Some((events, None));
            }
        })
        .flat_map(stream::iter),
    )
}

#[cfg(test)]
#[path = "../tests/unit/protocol/responses.rs"]
mod tests;
