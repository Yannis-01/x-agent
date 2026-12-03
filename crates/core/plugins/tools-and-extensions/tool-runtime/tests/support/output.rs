use serde_json::Value;
use std::sync::Arc;
use tool_execution_contracts::{
    ToolBodyOutput, ToolOutputDescriptor, ToolRawOutput, ToolResult, ToolRuntimeError,
};

pub fn raw_text(text: impl Into<String>) -> ToolBodyOutput {
    ToolBodyOutput::Produced(ToolRawOutput::new(Value::String(text.into())))
}
pub fn text_descriptor() -> ToolOutputDescriptor {
    Arc::new(|raw| {
        raw.value()
            .as_str()
            .map(ToolResult::text)
            .ok_or_else(|| ToolRuntimeError::Execution {
                detail: "fixture expected raw text".into(),
            })
    })
}
