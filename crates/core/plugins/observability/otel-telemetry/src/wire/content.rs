//! Trace-only GenAI content. Keep the field names and the removal policy together.
use super::{KeyValue, OpenSpan, Span, Value, attr, text};
use crate::content::{Body, LIMIT};
use serde_json::json;

const INPUT: &str = "gen_ai.input.messages";
const OUTPUT: &str = "gen_ai.output.messages";
const ARGUMENTS: &str = "gen_ai.tool.call.arguments";
const RESULT: &str = "gen_ai.tool.call.result";

pub(crate) fn is_body(attribute: &KeyValue) -> bool {
    matches!(attribute.key.as_str(), INPUT | OUTPUT | ARGUMENTS | RESULT)
}

pub(crate) fn omit_bodies(span: &mut Span, reason: &'static str) {
    let before = span.attributes.len();
    span.attributes.retain(|a| !is_body(a));
    if before != span.attributes.len() {
        span.attributes.push(text("codeagent.body.omitted", reason));
    }
}

#[derive(Clone, Copy)]
pub(crate) enum BodyField {
    UserMessage,
    AssistantMessage,
    ToolArguments,
    ToolResult,
}

impl OpenSpan {
    /// Returns whether the whole value was exported. A partial reply cannot be
    /// promoted to the final answer on the agent span.
    pub(crate) fn body(&mut self, field: BodyField, body: &Body) -> bool {
        use BodyField::*;
        let (key, truncation) = match field {
            UserMessage => (INPUT, "codeagent.input.truncated"),
            AssistantMessage => (OUTPUT, "codeagent.output.truncated"),
            ToolArguments => (ARGUMENTS, "codeagent.input.truncated"),
            ToolResult => (RESULT, "codeagent.output.truncated"),
        };
        if body.get().is_none() && !body.truncated {
            // Body capture disabled for this signal.
            return false;
        }
        let mut truncated = body.truncated;
        let value = body
            .render(matches!(field, ToolArguments))
            .map(|value| match field {
                UserMessage => message("user", value, &mut truncated),
                AssistantMessage => message("assistant", value, &mut truncated),
                ToolArguments | ToolResult => value,
            })
            .filter(|value| value.len() <= LIMIT);
        if let Some(value) = value {
            self.span
                .attributes
                .push(attr(key, Value::StringValue(value)));
        } else {
            truncated = true;
        }
        if truncated {
            self.span
                .attributes
                .push(attr(truncation, Value::BoolValue(true)));
        }
        !truncated
    }
}

// SemConv 1.41 permits JSON on spans for stores with string-valued attributes.
// Apply the limit to the encoded value, without cutting an escape or the envelope.
fn message(role: &str, mut content: String, truncated: &mut bool) -> String {
    let mut messages = json!([{"role": role, "parts": [{"type": "text", "content": ""}]}]);
    if role == "assistant" {
        // Reply completion carries no provider finish reason.
        messages[0]["finish_reason"] = json!("unknown");
    }
    let mut remaining = LIMIT - messages.to_string().len();
    if content.len() * 6 > remaining {
        for (index, ch) in content.char_indices() {
            let bytes = match ch {
                '"' | '\\' | '\n' | '\r' | '\t' | '\u{08}' | '\u{0c}' => 2,
                '\u{00}'..='\u{1f}' => 6,
                _ => ch.len_utf8(),
            };
            if bytes > remaining {
                content.truncate(index);
                *truncated = true;
                break;
            }
            remaining -= bytes;
        }
    }
    messages[0]["parts"][0]["content"] = serde_json::Value::String(content);
    messages.to_string()
}
