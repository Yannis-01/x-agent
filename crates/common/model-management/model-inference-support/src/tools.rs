//! 模型编解码器共用的工具调用编码和校验。

use core_contracts::ErrorCategory;
use core_contracts::{TextOperation, TextToolCall};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tool_execution_contracts::services::text_tool_name as tool_name;

/// 没有工具增量的协议也要区分“工具参数被截断”和“没有任何输出”。
/// 只携带标记，不把参数片段交给工具执行端。
pub const TRUNCATED_TOOL_CALL: &str = "tool_call.truncated";

pub fn truncated_tool_call() -> model_access_contracts::inference::Chunk {
    model_access_contracts::inference::Chunk::Extension {
        block_index: None,
        kind: TRUNCATED_TOOL_CALL.into(),
        payload: Value::Null,
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WireCall {
    #[serde(rename = "index", default, skip_serializing)]
    _index: Option<u32>,
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: FunctionCall,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FunctionCall {
    name: String,
    arguments: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ToolInput<T> {
    text: T,
}

impl WireCall {
    pub fn arguments(&self) -> &str {
        &self.function.arguments
    }

    pub fn from_fragments(id: String, kind: String, name: String, arguments: String) -> Self {
        Self {
            _index: None,
            id,
            kind,
            function: FunctionCall { name, arguments },
        }
    }

    pub fn encode(call: &TextToolCall, enabled: &[TextOperation]) -> Result<Self, ErrorCategory> {
        if !enabled.contains(&call.operation) || !valid_call_id(&call.call_id) {
            return Err(ErrorCategory::Validation);
        }
        Ok(Self {
            _index: None,
            id: call.call_id.clone(),
            kind: "function".into(),
            function: FunctionCall {
                name: tool_name(call.operation).into(),
                arguments: serde_json::to_string(&ToolInput { text: &call.text })
                    .map_err(|_| ErrorCategory::Internal)?,
            },
        })
    }

    pub fn into_structured(self) -> Result<(String, String, Value), ErrorCategory> {
        if self.kind != "function" || !valid_call_id(&self.id) || self.function.name.is_empty() {
            return Err(ErrorCategory::Validation);
        }
        let input: Value = serde_json::from_str(&self.function.arguments)
            .map_err(|_| ErrorCategory::Validation)?;
        if !input.is_object() {
            return Err(ErrorCategory::Validation);
        }
        Ok((self.id, self.function.name, input))
    }

    pub fn decode(self, enabled: &[TextOperation]) -> Result<TextToolCall, ErrorCategory> {
        if self.kind != "function" || !valid_call_id(&self.id) {
            return Err(ErrorCategory::Validation);
        }
        let operation = enabled
            .iter()
            .copied()
            .find(|operation| tool_name(*operation) == self.function.name)
            .ok_or(ErrorCategory::Validation)?;
        let ToolInput { text } =
            serde_json::from_str::<ToolInput<String>>(&self.function.arguments)
                .map_err(|_| ErrorCategory::Validation)?;
        Ok(TextToolCall {
            call_id: self.id,
            operation,
            text,
        })
    }
}

fn valid_call_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
#[path = "../tests/unit/protocol/tools/tests.rs"]
mod tests;
