//! 从 `Value` 直接投影 user / assistant 条目：绕过契约类型多层 `#[serde(flatten)]` 的慢路径。
//!
//! 只覆盖写入端会产出的标准形状；遇到类型不符、未知片段等任何不确定情况返回 `None`，
//! 由调用方回退到 `project_serde`，两者结果一致。

use super::*;

/// 不经 `TranscriptMessage` 的多层 `flatten` 反序列化，直接按已知字段投影 user / assistant 条目。
pub(super) fn fast_project(entry: &EntryValue) -> Option<Projected> {
    let fields = entry.as_object()?;
    match fields.get(TYPE)?.as_str()? {
        "user" => fast_project_user(fields),
        "assistant" => fast_project_assistant(fields),
        _ => None,
    }
}

fn fast_project_user(fields: &serde_json::Map<String, Value>) -> Option<Projected> {
    let mut uuid = String::new();
    let mut timestamp = String::new();
    let mut is_user_prompt = false;
    let mut meta = BTreeMap::new();
    let mut message: Option<&Value> = None;
    for (key, value) in fields {
        match key.as_str() {
            "type" | "sessionId" | "cwd" | "userType" | "version" => {
                if !value.is_string() {
                    return None;
                }
            }
            "uuid" => uuid = value.as_str()?.to_owned(),
            "parentUuid" | "logicalParentUuid" => {
                if !value.is_string() && !value.is_null() {
                    return None;
                }
            }
            "timestamp" => timestamp = value.as_str()?.to_owned(),
            "isSidechain" => {
                if !value.is_boolean() {
                    return None;
                }
            }
            "message" => message = Some(value),
            "isUserPrompt" => is_user_prompt = value.as_bool()?,
            // `MessageFlags` 的布尔字段。
            "isMeta" | "isAutoWakeUp" | "isCompactSummary" | "isVisibleInTranscriptOnly" => {
                match value {
                    Value::Null => {}
                    Value::Bool(flag) => {
                        meta.insert(key.clone(), Value::Bool(*flag));
                    }
                    _ => return None,
                }
            }
            // `MessageFlags` 的字符串字段。
            "entrypoint" | "teamName" | "agentName" | "promptId" | "gitBranch" | "slug"
            | "agentId" => match value {
                Value::Null => {}
                Value::String(text) => {
                    meta.insert(key.clone(), Value::String(text.clone()));
                }
                _ => return None,
            },
            "toolUseResult" => {
                if !value.is_null() {
                    meta.insert(key.clone(), value.clone());
                }
            }
            // 信封字段：参与解析但不进消息头 meta。
            "format" | "_codeagentRevision" => {}
            _ => {
                meta.insert(key.clone(), value.clone());
            }
        }
    }
    if is_user_prompt {
        meta.insert(USER_PROMPT.to_owned(), Value::Bool(true));
    }
    let message = message?.as_object()?;
    let mut id = String::new();
    let mut synthesized = false;
    let mut content_value: Option<&Value> = None;
    for (key, value) in message {
        match key.as_str() {
            "id" => id = value.as_str()?.to_owned(),
            "role" => {
                if !value.is_string() {
                    return None;
                }
            }
            "content" => content_value = Some(value),
            "synthesized" => synthesized = value.as_bool()?,
            "metadata" => {
                if !value.is_null() && !value.is_object() {
                    return None;
                }
            }
            _ => {}
        }
    }
    let content = match content_value? {
        Value::String(text) => vec![MessageBlock::Text { text: text.clone() }],
        Value::Array(items) => {
            let mut blocks = Vec::with_capacity(items.len());
            for item in items {
                blocks.push(block_from_part(item)?);
            }
            blocks
        }
        _ => return None,
    };
    let is_mute = take_mute(&mut meta);
    let subtype = conversation_subtype(&meta);
    let head = MessageHead {
        id: MessageId(id),
        uuid,
        timestamp,
        is_persist: true,
        is_mute,
        meta,
    };
    let body = ConversationMessage {
        head,
        subtype,
        content,
        model_response_id: None,
        usage: None,
        synthesized,
        is_api_error: false,
        stop_reason: None,
    };
    let message = if body
        .content
        .iter()
        .any(|block| matches!(block, MessageBlock::ToolResult { .. }))
    {
        Message::Tool(body)
    } else {
        Message::User(body)
    };
    Some(Projected::Message(message))
}

fn fast_project_assistant(fields: &serde_json::Map<String, Value>) -> Option<Projected> {
    let mut uuid = String::new();
    let mut timestamp = String::new();
    let mut message: Option<&Value> = None;
    for (key, value) in fields {
        match key.as_str() {
            "type" | "sessionId" | "cwd" | "userType" | "version" => {
                if !value.is_string() {
                    return None;
                }
            }
            "uuid" => uuid = value.as_str()?.to_owned(),
            "parentUuid" | "logicalParentUuid" => {
                if !value.is_string() && !value.is_null() {
                    return None;
                }
            }
            "timestamp" => timestamp = value.as_str()?.to_owned(),
            "isSidechain" => {
                if !value.is_boolean() {
                    return None;
                }
            }
            "message" => message = Some(value),
            // assistant 条目没有顶层 meta/flags 平铺，未知字段被 serde 忽略。
            _ => {}
        }
    }
    let message = message?.as_object()?;
    let mut id = String::new();
    let mut provider_id: Option<String> = None;
    let mut model_id: Option<String> = None;
    let mut metadata = BTreeMap::new();
    let mut content_value: Option<&Value> = None;
    let mut usage_value: Option<&Value> = None;
    let mut is_api_error = false;
    let mut stop_reason: Option<String> = None;
    let mut model_response_id: Option<String> = None;
    let mut synthesized = false;
    for (key, value) in message {
        match key.as_str() {
            "id" => id = value.as_str()?.to_owned(),
            "type" | "role" => {
                if !value.is_string() {
                    return None;
                }
            }
            "content" => content_value = Some(value),
            "providerId" => provider_id = optional_string(Some(value))?,
            "modelId" => model_id = optional_string(Some(value))?,
            "metadata" => {
                metadata = match value {
                    Value::Null => BTreeMap::new(),
                    Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    _ => return None,
                };
            }
            "usage" => usage_value = Some(value),
            "isApiError" => is_api_error = value.as_bool()?,
            "stopReason" => stop_reason = optional_string(Some(value))?,
            "modelResponseId" => model_response_id = optional_string(Some(value))?,
            "synthesized" => synthesized = value.as_bool()?,
            _ => {}
        }
    }
    if let Some(provider_id) = provider_id {
        metadata.insert(PROVIDER_ID.to_owned(), Value::String(provider_id));
    }
    if let Some(model_id) = model_id {
        metadata.insert(MODEL_ID.to_owned(), Value::String(model_id));
    }
    let mut meta = metadata;
    let items = content_value?.as_array()?;
    let mut content = Vec::with_capacity(items.len());
    for item in items {
        content.push(block_from_part(item)?);
    }
    let usage = match usage_value {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(usage_from_map(map)?),
        Some(_) => return None,
    };
    let is_mute = take_mute(&mut meta);
    let head = MessageHead {
        id: MessageId(id),
        uuid,
        timestamp,
        is_persist: true,
        is_mute,
        meta,
    };
    let body = ConversationMessage {
        head,
        subtype: None,
        content,
        model_response_id,
        usage,
        synthesized,
        is_api_error,
        stop_reason,
    };
    Some(Projected::Message(Message::Assistant(body)))
}

fn take_mute(meta: &mut BTreeMap<String, Value>) -> bool {
    meta.remove(MUTE)
        .or_else(|| meta.remove(MUTE_SNAKE))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn optional_string(value: Option<&Value>) -> Option<Option<String>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    }
}

/// 转录内容块（`type` 判别）→ 会话消息块；未知类型或缺字段放弃快速路径。
fn block_from_part(value: &Value) -> Option<MessageBlock> {
    let fields = value.as_object()?;
    match fields.get("type")?.as_str()? {
        "text" => Some(MessageBlock::Text {
            text: fields.get("text")?.as_str()?.to_owned(),
        }),
        "thinking" => Some(MessageBlock::Thinking {
            thinking: fields.get("thinking")?.as_str()?.to_owned(),
        }),
        "tool_use" => Some(MessageBlock::ToolUse {
            id: ToolCallId::new(fields.get("id")?.as_str()?.to_owned()),
            name: fields.get("name")?.as_str()?.to_owned(),
            input: fields.get("input")?.clone(),
        }),
        "tool_result" => {
            let is_error = match fields.get("is_error") {
                None => false,
                Some(Value::Bool(flag)) => *flag,
                Some(_) => return None,
            };
            Some(MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new(fields.get("tool_use_id")?.as_str()?.to_owned()),
                content: fields.get("content")?.clone(),
                is_error,
            })
        }
        "image" => Some(MessageBlock::Image {
            value: fields.get("value")?.clone(),
        }),
        "document" => Some(MessageBlock::Document {
            value: fields.get("value")?.clone(),
        }),
        _ => None,
    }
}

fn usage_from_map(map: &serde_json::Map<String, Value>) -> Option<NormalizedTokenUsage> {
    let field = |key: &str| match map.get(key) {
        Some(Value::Number(number)) => number.as_u64(),
        _ => None,
    };
    Some(NormalizedTokenUsage {
        input_tokens: field("input_tokens")?,
        output_tokens: field("output_tokens")?,
        cache_creation_input_tokens: field("cache_creation_input_tokens")?,
        cache_read_input_tokens: field("cache_read_input_tokens")?,
    })
}
