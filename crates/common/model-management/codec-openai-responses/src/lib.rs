//! OpenAI Responses 的单次请求编码和流式/普通响应归一。

use agent_model_inference_support::{
    UpstreamError, WireFrames, WireModelControls, protocol_failure, tools::WireCall,
};
mod codec;
mod structured;
use bytes::Bytes;
pub use codec::{OpenAiResponsesCodec, PATH};
use core_contracts::{
    ErrorCategory, KernelMessage, KernelModelRequest, ModelFailure, ModelFailureDetail, ModelUsage,
    TextOperation, TextToolFeedback,
};
use futures_util::{Stream, StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, BlockHeader, CallControls, Chunk, ContentBlock, ContentBlockType, ModelReply,
    ReasoningDelta, StopReason,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use tool_execution_contracts::services::{TextToolCatalog, text_tool_name};

const MAX_STREAM_TEXT_BYTES: usize = 1024 * 1024;

fn encode(
    request: &KernelModelRequest<'_>,
    model: &str,
    enabled_tools: &[TextOperation],
    tool_catalog: &TextToolCatalog,
    streaming: bool,
    controls: WireModelControls,
    request_controls: Option<(&AdapterCall, &CallControls)>,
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
    let tools = request_controls.map_or_else(
        || {
            enabled_tools
                .iter()
                .map(|operation| {
                    let def = tool_catalog.definition(*operation);
                    json!({
                        "type":"function", "name":def.name, "description":def.description,
                        "parameters":tool_catalog.input_schema(), "strict":true
                    })
                })
                .collect()
        },
        |(call, _)| structured::tools(&call.tools, true),
    );
    let mut controls = controls;
    controls.output_tokens = controls
        .output_tokens
        .or((request.remaining_tokens != u64::MAX).then_some(request.remaining_tokens));
    payload(
        model,
        input,
        instructions,
        tools,
        OutputOptions {
            parallel: false,
            request_controls,
        },
        streaming,
        controls,
    )
}

struct OutputOptions<'a> {
    parallel: bool,
    request_controls: Option<(&'a AdapterCall, &'a CallControls)>,
}

fn payload(
    model: &str,
    input: Vec<Value>,
    instructions: Vec<&str>,
    tools: Vec<Value>,
    options: OutputOptions<'_>,
    streaming: bool,
    controls: WireModelControls,
) -> Result<Bytes, ErrorCategory> {
    let mut payload = json!({"model":model,"input":input,"stream":streaming,"store":false});
    let output_tokens = controls.output_tokens;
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
    if !tools.is_empty() {
        payload["tools"] = tools.into();
        payload["parallel_tool_calls"] = options.parallel.into();
    }
    if let Some((call, controls)) = options.request_controls {
        agent_model_inference_support::openai::OpenAiApi::Responses.apply(
            &mut payload,
            call,
            controls,
        )?;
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
    Reasoning {
        id: Option<String>,
        summary: Option<Vec<SummaryPart>>,
    },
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

// Only public summary text is model output. Never project opaque content or signatures.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SummaryPart {
    SummaryText {
        text: String,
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
    #[serde(rename = "response.reasoning_summary_text.delta")]
    SummaryDelta {
        output_index: u32,
        summary_index: u32,
        item_id: String,
        delta: String,
    },
    #[serde(rename = "response.reasoning_summary_text.done")]
    SummaryDone {
        output_index: u32,
        summary_index: u32,
        item_id: String,
        text: String,
    },
    #[serde(rename = "response.reasoning_summary_part.done")]
    SummaryPartDone {
        output_index: u32,
        summary_index: u32,
        item_id: String,
        part: SummaryPart,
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
            Self::TextDelta { delta, .. }
            | Self::SummaryDelta { delta, .. }
            | Self::FunctionDelta { delta, .. } => !delta.is_empty(),
            Self::TextDone { text, .. }
            | Self::SummaryDone { text, .. }
            | Self::SummaryPartDone {
                part: SummaryPart::SummaryText { text },
                ..
            } => !text.is_empty(),
            Self::FunctionDone { arguments, .. } => !arguments.is_empty(),
            _ => false,
        }
    }
}

#[derive(Clone)]
enum ToolSet {
    // The kernel compatibility API permits exactly one fixed text operation.
    Fixed(Vec<TextOperation>),
    Declared(HashSet<String>),
}

impl ToolSet {
    fn validate(&self, call: WireCall) -> Result<(String, String, Value), ErrorCategory> {
        match self {
            Self::Fixed(operations) => {
                let call = call.decode(operations)?;
                Ok((
                    call.call_id,
                    text_tool_name(call.operation).into(),
                    json!({"text":call.text}),
                ))
            }
            Self::Declared(names) => {
                let (id, name, input) = call.into_structured()?;
                if !names.contains(&name) {
                    return Err(ErrorCategory::Validation);
                }
                Ok((id, name, input))
            }
        }
    }
}

struct Assembly {
    header: BlockHeader,
    header_sent: bool,
    response_id: Option<String>,
    texts: BTreeMap<(u32, u32), SeenBlock>,
    summaries: BTreeMap<(u32, u32), SeenBlock>,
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

fn thinking_delta(block_index: u32, text: String) -> Chunk {
    Chunk::ReasoningDelta {
        block_index,
        delta: ReasoningDelta::Thinking {
            text,
            signature: None,
        },
    }
}

impl SeenBlock {
    fn new(next: &mut u32, item_id: String) -> Self {
        let index = *next;
        *next += 1;
        Self {
            index,
            item_id,
            fragments: String::new(),
            done: None,
        }
    }

    fn matches(&self, item_id: &str, snapshot: &str) -> bool {
        self.item_id == item_id
            && snapshot.starts_with(&self.fragments)
            && self.done.as_deref().is_none_or(|done| done == snapshot)
    }
}

impl Assembly {
    fn new(header: BlockHeader) -> Self {
        Self {
            header,
            header_sent: false,
            response_id: None,
            texts: BTreeMap::new(),
            summaries: BTreeMap::new(),
            calls: BTreeMap::new(),
            next_block: 0,
            seen_bytes: 0,
        }
    }
    fn header(&mut self, header: Header) -> Option<Chunk> {
        if self.header_sent {
            return None;
        }
        self.header_sent = true;
        self.response_id = header.id.clone();
        if let Some(id) = header.id {
            self.header.model_request_id = Some(id);
        }
        if let Some(model) = header.model {
            self.header.resolved_model_id = model;
        }
        Some(Chunk::Start(self.header.clone()))
    }

    fn summary(
        &mut self,
        key: (u32, u32),
        item_id: String,
        text: String,
        snapshot: bool,
    ) -> Result<Vec<Chunk>, ErrorCategory> {
        self.budget_fragment(text.len())?;
        if text.is_empty() && !self.summaries.contains_key(&key) {
            return Ok(Vec::new());
        }
        let mut chunks: Vec<_> = self
            .header(Header {
                id: None,
                model: None,
            })
            .into_iter()
            .collect();
        let block = self
            .summaries
            .entry(key)
            .or_insert_with(|| SeenBlock::new(&mut self.next_block, item_id.clone()));
        if snapshot {
            finish_fragment(block, &item_id, text)?;
        } else {
            append_fragment(block, &item_id, &text)?;
            if !text.is_empty() {
                if block.fragments.len() == text.len() {
                    chunks.push(Chunk::BlockStart {
                        block_index: block.index,
                        r#type: ContentBlockType::Reasoning,
                    });
                }
                chunks.push(thinking_delta(block.index, text));
            }
        }
        Ok(chunks)
    }

    fn budget_fragment(&mut self, bytes: usize) -> Result<(), ErrorCategory> {
        self.seen_bytes = self.seen_bytes.saturating_add(bytes);
        if self.seen_bytes > MAX_STREAM_TEXT_BYTES {
            return Err(ErrorCategory::ResourceExhausted);
        }
        Ok(())
    }

    fn accept(&mut self, event: Event) -> Result<Vec<Chunk>, ErrorCategory> {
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
                let block = self
                    .texts
                    .entry((output_index, content_index))
                    .or_insert_with(|| SeenBlock::new(&mut self.next_block, item_id.clone()));
                if block.fragments.is_empty() && !delta.is_empty() {
                    chunks.push(Chunk::BlockStart {
                        block_index: block.index,
                        r#type: ContentBlockType::Text,
                    });
                }
                append_fragment(block, &item_id, &delta)?;
                if !delta.is_empty() {
                    chunks.push(Chunk::TextDelta {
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
                let block = self
                    .texts
                    .entry((output_index, content_index))
                    .or_insert_with(|| SeenBlock::new(&mut self.next_block, item_id.clone()));
                finish_fragment(block, &item_id, text)?;
                Vec::new()
            }
            Event::SummaryDelta {
                output_index,
                summary_index,
                item_id,
                delta,
            } => self.summary((output_index, summary_index), item_id, delta, false)?,
            Event::SummaryDone {
                output_index,
                summary_index,
                item_id,
                text,
            }
            | Event::SummaryPartDone {
                output_index,
                summary_index,
                item_id,
                part: SummaryPart::SummaryText { text },
            } => self.summary((output_index, summary_index), item_id, text, true)?,
            Event::SummaryPartDone {
                part: SummaryPart::Other,
                ..
            } => Vec::new(),
            Event::FunctionDelta {
                output_index,
                item_id,
                delta,
            } => {
                self.budget_fragment(delta.len())?;
                let block = self
                    .calls
                    .entry(output_index)
                    .or_insert_with(|| SeenBlock::new(&mut self.next_block, item_id.clone()));
                append_fragment(block, &item_id, &delta)?;
                Vec::new()
            }
            Event::FunctionDone {
                output_index,
                item_id,
                arguments,
            } => {
                self.budget_fragment(arguments.len())?;
                let block = self
                    .calls
                    .entry(output_index)
                    .or_insert_with(|| SeenBlock::new(&mut self.next_block, item_id.clone()));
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
        enabled_tools: &ToolSet,
    ) -> Result<(Vec<Chunk>, ModelReply), ModelFailure> {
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
        let mut blocks = Vec::new();
        let mut call_ids = HashSet::new();
        let mut has_function = !self.calls.is_empty();
        let mut has_text = false;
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
                        let block = self
                            .texts
                            .entry(key)
                            .or_insert_with(|| SeenBlock::new(&mut self.next_block, id.clone()));
                        if !block.matches(&id, &text) {
                            return Err(failure(ErrorCategory::Validation));
                        }
                        if block.fragments.is_empty() {
                            chunks.push(Chunk::BlockStart {
                                block_index: block.index,
                                r#type: ContentBlockType::Text,
                            });
                        }
                        let suffix = text[block.fragments.len()..].to_owned();
                        if !suffix.is_empty() {
                            chunks.push(Chunk::TextDelta {
                                block_index: block.index,
                                text: suffix,
                            });
                        }
                        has_text |= !text.is_empty();
                        let content = ContentBlock::Text {
                            text,
                            citations: None,
                            cache_control: None,
                        };
                        chunks.push(Chunk::BlockCompleted {
                            block_index: block.index,
                            block: content.clone(),
                        });
                        blocks.push(content);
                        self.texts.remove(&key);
                    }
                }
                OutputItem::Reasoning { id, summary } => {
                    if matches!(enabled_tools, ToolSet::Fixed(_)) {
                        continue;
                    }
                    for (part_index, part) in summary.unwrap_or_default().into_iter().enumerate() {
                        let SummaryPart::SummaryText { text } = part else {
                            continue;
                        };
                        if text.is_empty() {
                            continue;
                        }
                        let key = (output_index as u32, part_index as u32);
                        let id = id.as_deref().unwrap_or_default();
                        let block = self
                            .summaries
                            .remove(&key)
                            .unwrap_or_else(|| SeenBlock::new(&mut self.next_block, id.to_owned()));
                        if !block.matches(id, &text) {
                            return Err(failure(ErrorCategory::Validation));
                        }
                        if block.fragments.is_empty() {
                            chunks.push(Chunk::BlockStart {
                                block_index: block.index,
                                r#type: ContentBlockType::Reasoning,
                            });
                        }
                        let suffix = &text[block.fragments.len()..];
                        if !suffix.is_empty() {
                            chunks.push(thinking_delta(block.index, suffix.into()));
                        }
                        let content = ContentBlock::Thinking {
                            thinking: text,
                            signature: None,
                        };
                        chunks.push(Chunk::BlockCompleted {
                            block_index: block.index,
                            block: content.clone(),
                        });
                        blocks.push(content);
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
                    has_function = true;
                    let block = self
                        .calls
                        .entry(key)
                        .or_insert_with(|| SeenBlock::new(&mut self.next_block, id.clone()));
                    if !block.matches(&id, &arguments) {
                        return Err(failure(ErrorCategory::Validation));
                    }
                    // 只有明确成功终态的完整工具才可执行。截断时保留文字。
                    if !incomplete {
                        if status.is_some_and(|status| status != ResponseStatus::Completed)
                            || !call_ids.insert(call_id.clone())
                        {
                            return Err(failure(ErrorCategory::Validation));
                        }
                        let call =
                            WireCall::from_fragments(call_id, "function".into(), name, arguments);
                        let (id, name, input) = enabled_tools.validate(call).map_err(failure)?;
                        chunks.push(Chunk::BlockStart {
                            block_index: block.index,
                            r#type: ContentBlockType::ToolUse {
                                id: Some(id.clone()),
                                name: Some(name.clone()),
                            },
                        });
                        let content = ContentBlock::ToolUse {
                            id,
                            name,
                            input,
                            caller: None,
                            cache_control: None,
                        };
                        chunks.push(Chunk::BlockCompleted {
                            block_index: block.index,
                            block: content.clone(),
                        });
                        blocks.push(content);
                    }
                    self.calls.remove(&key);
                }
                OutputItem::Other => {}
            }
        }
        if !self.texts.is_empty()
            || !self.summaries.is_empty()
            || (!incomplete && !self.calls.is_empty())
        {
            return Err(failure(ErrorCategory::Validation));
        }
        if matches!(enabled_tools, ToolSet::Fixed(_))
            && !call_ids.is_empty()
            && (has_text || call_ids.len() != 1)
        {
            return Err(failure(ErrorCategory::Validation));
        }
        let finish = if incomplete {
            // 固定工具接口必须返回正文或动作，结构化调用可单独交付停止原因和用量。
            if !has_text && matches!(enabled_tools, ToolSet::Fixed(_)) {
                return Err(failure(ErrorCategory::ResourceExhausted));
            }
            if has_function && matches!(enabled_tools, ToolSet::Declared(_)) {
                chunks.push(agent_model_inference_support::tools::truncated_tool_call());
            }
            StopReason::MaxTokens
        } else if !call_ids.is_empty() {
            StopReason::ToolUse
        } else if has_text {
            StopReason::EndTurn
        } else {
            return Err(failure(ErrorCategory::Validation));
        };
        chunks.push(Chunk::Usage(usage));
        Ok((
            chunks,
            ModelReply {
                message_id: self.header.message_id.clone(),
                content: blocks,
                usage,
                finish,
            },
        ))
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

fn decode(
    body: &[u8],
    enabled_tools: &ToolSet,
    header: BlockHeader,
) -> Result<(Vec<Chunk>, ModelReply), ModelFailure> {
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
    Assembly::new(header).terminal(response, enabled_tools)
}

pub(crate) fn has_model_content(frame: &model_access_contracts::inference::Frame) -> bool {
    serde_json::from_slice::<Event>(&frame.data).is_ok_and(|event| event.has_model_content())
}

fn decode_frames<'a>(
    frames: WireFrames<'a>,
    enabled_tools: ToolSet,
    header: BlockHeader,
) -> impl Stream<Item = Chunk> + Send + 'a {
    let state = (frames, Assembly::new(header), enabled_tools);
    Box::pin(
        stream::unfold(Some(state), move |state| async move {
            let (mut frames, mut assembly, enabled_tools) = state?;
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
                if matches!(
                    event,
                    Ok(Some(
                        Event::Completed { .. } | Event::Failed { .. } | Event::Incomplete { .. }
                    ))
                ) {
                    agent_model_inference_support::observation::record_terminal();
                }
                let terminal = match event {
                    Ok(Some(Event::Completed { response }))
                        if response.status == ResponseStatus::Completed =>
                    {
                        assembly.terminal(response, &enabled_tools)
                    }
                    Ok(Some(Event::Incomplete { response }))
                        if response.status == ResponseStatus::Incomplete =>
                    {
                        assembly.terminal(response, &enabled_tools)
                    }
                    Ok(Some(Event::Failed { response }))
                        if response.status == ResponseStatus::Failed =>
                    {
                        assembly.terminal(response, &enabled_tools)
                    }
                    Ok(Some(
                        Event::Completed { .. } | Event::Incomplete { .. } | Event::Failed { .. },
                    )) => Err(protocol_failure(ErrorCategory::Validation)),
                    Ok(Some(Event::Error { error, fields })) => {
                        Err(error.unwrap_or(fields).embedded_failure())
                    }
                    Ok(Some(
                        Event::SummaryDelta { .. }
                        | Event::SummaryDone { .. }
                        | Event::SummaryPartDone { .. },
                    )) if matches!(enabled_tools, ToolSet::Fixed(_)) => continue,
                    Ok(Some(event)) => match assembly.accept(event) {
                        Ok(chunks) if chunks.is_empty() => continue,
                        Ok(chunks) => {
                            return Some((chunks, Some((frames, assembly, enabled_tools))));
                        }
                        Err(error) => Err(protocol_failure(error)),
                    },
                    Ok(None) => Err(
                        agent_model_inference_support::observation::Truncation::MissingTerminal
                            .failure(),
                    ),
                    Err(error) => Err(error),
                };
                let (mut events, finish) = match terminal {
                    Ok((events, reply)) => (events, Ok(reply)),
                    Err(error) => (Vec::new(), Err(error)),
                };
                events.push(Chunk::Finish(finish.map_err(Into::into)));
                return Some((events, None));
            }
        })
        .flat_map(stream::iter),
    )
}

#[cfg(test)]
#[path = "../tests/unit/protocol/responses.rs"]
mod tests;
