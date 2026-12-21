//! Explicit request constraints shared by the two OpenAI protocols.
use core_contracts::ErrorCategory;
use model_access_contracts::inference::{AdapterCall, CallControls, ToolChoice};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub enum OpenAiApi {
    Chat,
    Responses,
}

/// Validate against this call, including adapters which consume overrides without a codec.
/// The codec repeats this check because a request hook may replace the tool list.
pub fn validate_constraints(
    call: &AdapterCall,
    controls: &CallControls,
) -> Result<(), ErrorCategory> {
    if call.task_budget.is_some() || call.tools.iter().any(|tool| tool.allowed_callers.is_some()) {
        return Err(ErrorCategory::Validation);
    }
    match &controls.tool_choice {
        Some(ToolChoice::Any { .. }) if call.tools.is_empty() => Err(ErrorCategory::Validation),
        Some(ToolChoice::Tool { name, .. })
            if name.trim().is_empty()
                || call.tools.iter().filter(|tool| tool.name == *name).count() != 1 =>
        {
            Err(ErrorCategory::Validation)
        }
        _ => Ok(()),
    }
}

impl OpenAiApi {
    /// Apply only explicit controls. The fixed-tool Responses path remains serial.
    pub fn apply(
        self,
        body: &mut Value,
        call: &AdapterCall,
        controls: &CallControls,
    ) -> Result<(), ErrorCategory> {
        validate_constraints(call, controls)?;
        if let Some(choice) = &controls.tool_choice {
            let (value, disable_parallel) = match choice {
                ToolChoice::Auto {
                    disable_parallel_tool_use,
                } => (json!("auto"), *disable_parallel_tool_use),
                ToolChoice::None => (json!("none"), None),
                ToolChoice::Any {
                    disable_parallel_tool_use,
                } => (json!("required"), *disable_parallel_tool_use),
                ToolChoice::Tool {
                    name,
                    disable_parallel_tool_use,
                } => {
                    let named = match self {
                        Self::Chat => json!({"type":"function","function":{"name":name}}),
                        Self::Responses => json!({"type":"function","name":name}),
                    };
                    (named, *disable_parallel_tool_use)
                }
                _ => return Err(ErrorCategory::Validation),
            };
            body["tool_choice"] = value;
            if let Some(disabled) = disable_parallel.filter(|_| !call.tools.is_empty()) {
                if !disabled && body["parallel_tool_calls"] == false {
                    return Err(ErrorCategory::Validation);
                }
                body["parallel_tool_calls"] = (!disabled).into();
            }
        }
        if let Some(format) = &controls.output_format {
            let normalized = self.format(&format.0)?;
            match self {
                Self::Chat => body["response_format"] = normalized,
                Self::Responses => body["text"]["format"] = normalized,
            }
        }
        Ok(())
    }

    // Accept either API's schema envelope, but never mix the two or drop unknown constraints.
    fn format(self, format: &Value) -> Result<Value, ErrorCategory> {
        let invalid = ErrorCategory::Validation;
        let mut fields = format.as_object().ok_or(invalid)?.clone();
        match fields.remove("type").as_ref().and_then(Value::as_str) {
            Some("json_object" | "text") if fields.is_empty() => return Ok(format.clone()),
            Some("json_schema") => {}
            _ => return Err(invalid),
        }
        if let Some(nested) = fields.remove("json_schema") {
            if !fields.is_empty() {
                return Err(invalid);
            }
            let Value::Object(schema) = nested else {
                return Err(invalid);
            };
            fields = schema;
        }
        let name = fields.get("name").and_then(Value::as_str).ok_or(invalid)?;
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !fields.get("schema").is_some_and(Value::is_object)
            || fields.get("strict").is_some_and(|v| !v.is_boolean())
            || fields.get("description").is_some_and(|v| !v.is_string())
            || fields
                .keys()
                .any(|key| !matches!(key.as_str(), "name" | "schema" | "strict" | "description"))
        {
            return Err(invalid);
        }
        match self {
            Self::Chat => Ok(json!({"type":"json_schema","json_schema":fields})),
            Self::Responses => {
                fields.insert("type".into(), "json_schema".into());
                Ok(Value::Object(fields))
            }
        }
    }
}
