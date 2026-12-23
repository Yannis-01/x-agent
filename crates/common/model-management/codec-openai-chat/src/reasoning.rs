//! Chat reasoning fields are alternatives. Only extract recognized text, never opaque data.
use core_contracts::ErrorCategory;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
pub(super) struct Fields {
    reasoning_content: Option<Value>,
    reasoning: Option<Value>,
    reasoning_details: Option<Value>,
}

impl Fields {
    /// Only recognized textual deltas may extend a finished response.
    pub(super) fn valid_tail(&self) -> bool {
        [&self.reasoning_content, &self.reasoning]
            .into_iter()
            .all(|field| field.as_ref().is_none_or(Value::is_string))
            && self.reasoning_details.as_ref().is_none_or(|value| {
                value.as_array().is_some_and(|items| {
                    items.iter().all(|item| {
                        item.get("type").and_then(Value::as_str) == Some("reasoning.text")
                            && item.get("text").is_some_and(Value::is_string)
                    })
                })
            })
    }

    pub(super) fn text(&self) -> Option<String> {
        for value in [&self.reasoning_content, &self.reasoning] {
            if let Some(Value::String(text)) = value
                && !text.is_empty()
            {
                return Some(text.clone());
            }
        }
        let details = self.reasoning_details.as_ref()?.as_array()?;
        let text: String = details
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("reasoning.text"))
            .filter_map(|item| item.get("text")?.as_str())
            .collect();
        (!text.is_empty()).then_some(text)
    }
}

/// Only the very first content prefix can open a reasoning block.
/// Hold at most one incomplete delimiter between frames.
#[derive(Default)]
pub(super) enum Tags {
    #[default]
    Off,
    Prefix(String),
    Thinking {
        close: &'static str,
        tail: String,
    },
}

impl Tags {
    pub(super) fn new(enabled: bool) -> Self {
        if enabled {
            Self::Prefix(String::new())
        } else {
            Self::Off
        }
    }

    pub(super) fn split(
        &mut self,
        content: Option<String>,
        finished: bool,
    ) -> Result<(Option<String>, Option<String>), ErrorCategory> {
        if matches!(self, Self::Off) {
            return Ok((content, None));
        }
        let mut input = content.unwrap_or_default();
        if let Self::Prefix(prefix) = self {
            input.insert_str(0, prefix);
            let tags = [("<think>", "</think>"), ("<thinking>", "</thinking>")];
            if let Some((open, close)) = tags.into_iter().find(|(open, _)| input.starts_with(open))
            {
                input.drain(..open.len());
                *self = Self::Thinking {
                    close,
                    tail: String::new(),
                };
            } else if !finished && tags.iter().any(|(open, _)| open.starts_with(&input)) {
                *prefix = input;
                return Ok((None, None));
            } else {
                *self = Self::Off;
                return Ok((nonempty(input), None));
            }
        }
        let Self::Thinking { close, tail } = self else {
            unreachable!()
        };
        input.insert_str(0, tail);
        if let Some((thinking, text)) = input.split_once(*close) {
            *self = Self::Off;
            return Ok((nonempty(text.into()), nonempty(thinking.into())));
        }
        if finished {
            // Do not execute tools from an unterminated reasoning block.
            return Err(ErrorCategory::Validation);
        }
        let pending = input
            .rfind('<')
            .filter(|&i| close.starts_with(&input[i..]))
            .unwrap_or(input.len());
        *tail = input.split_off(pending);
        Ok((None, nonempty(input)))
    }
}

fn nonempty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}
