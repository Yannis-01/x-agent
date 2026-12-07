//! The model-facing `WebFetch` tool: schema, validation and execution. It
//! never touches the network; retrieval belongs to the web access seam.

use crate::render::render_fetch_output;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tool_execution_contracts::*;
use web_contracts::{
    WebError, WebErrorCode, WebFetchBody, WebFetchRequest, WebFetchResult, WebRuntime,
};

pub const FETCH_TOOL_NAME: &str = "WebFetch";

/// Maximum characters of one fetch output.
pub const FETCH_MAX_OUTPUT_CHARS: usize = 100_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    url: String,
}

fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(FETCH_TOOL_NAME).expect("constant name"),
        detail: detail.into(),
    }
}

fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    if value.get("url").is_some_and(Value::is_null) {
        return Err(invalid("url must be a non-empty string"));
    }
    let input: Input =
        serde_json::from_value(value.clone()).map_err(|_| invalid("expected a url string only"))?;
    if input.url.trim().is_empty() {
        return Err(invalid("url must be a non-empty string"));
    }
    Ok(input)
}

/// Build the `WebFetch` definition for one registration.
pub fn fetch_definition(web: Arc<WebRuntime>) -> Result<ToolDefinition, ToolRuntimeError> {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["url"],
        "properties": {
            "url": {"type": "string", "minLength": 1, "description": "The URL to fetch content from"}
        }
    });
    let description = "Fetch content from a URL and return it as markdown text. \
        Only public http and https URLs are supported; authenticated or private URLs fail. \
        Cross-host redirects are not followed: the result reports the redirect target so it can be fetched explicitly.";
    let mode: ToolExecutionModeResolver = Arc::new(|_: &Value| Ok(ToolExecutionMode::Parallel));
    let validator: ToolInputValidator = Arc::new(|value: &Value| parse(value).map(|_| ()));
    let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
        let web = Arc::clone(&web);
        Box::pin(async move {
            let input = parse(execution.prepared().effective_arguments())?;
            Ok(match web.fetch(WebFetchRequest { url: input.url }).await {
                Ok(result) => ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                    "kind": "fetched",
                    "url": result.url,
                    "status_code": result.status_code,
                    "truncated": result.truncated,
                    "content_type": match result.body {
                        WebFetchBody::Html { .. } => "html",
                        WebFetchBody::Text { .. } => "text",
                    },
                    "body": match result.body {
                        WebFetchBody::Html { content } | WebFetchBody::Text { content } => content,
                    },
                }))),
                Err(error) => ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                    "kind": "error",
                    "code": format!("{:?}", error.code),
                    "message": error_message(&error),
                }))),
            })
        })
    });
    Ok(ToolDefinition::new(
        ToolName::new(FETCH_TOOL_NAME)?,
        description,
        schema,
        Vec::new(),
        Some(mode),
        executor,
        Arc::new(describe),
    )?
    .with_effect(ToolEffect::ReadOnly)
    .with_validate_input(validator))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RawOutput {
    Fetched {
        url: String,
        status_code: u16,
        truncated: bool,
        content_type: FetchType,
        body: String,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum FetchType {
    Html,
    Text,
}

fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: RawOutput =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "WebFetch descriptor received invalid raw output".into(),
        })?;
    Ok(match output {
        RawOutput::Fetched {
            url,
            status_code,
            truncated,
            content_type,
            body,
        } => {
            let body = match content_type {
                FetchType::Html => WebFetchBody::Html { content: body },
                FetchType::Text => WebFetchBody::Text { content: body },
            };
            let rendered = render_fetch_output(
                &WebFetchResult {
                    url: url.clone(),
                    status_code,
                    body,
                    truncated,
                },
                FETCH_MAX_OUTPUT_CHARS,
            );
            ToolResult {
                content: rendered.text,
                structured: Some(json!({
                    "url": url,
                    "status_code": status_code,
                    "truncated": rendered.truncated,
                })),
                truncated: rendered.truncated,
                is_error: false,
            }
        }
        RawOutput::Error { code, message } => ToolResult {
            content: message,
            structured: Some(json!({"error": code})),
            is_error: true,
            truncated: false,
        },
    })
}

fn error_message(error: &WebError) -> String {
    match error.code {
        WebErrorCode::InvalidUrl => format!("Invalid URL: {}", error.message),
        WebErrorCode::BlockedUrl => "This URL is blocked by policy.".to_owned(),
        WebErrorCode::UnsupportedContentType => {
            "The URL returned a content type that cannot be read as text.".to_owned()
        }
        WebErrorCode::TooLarge => "The response exceeded the size limit.".to_owned(),
        WebErrorCode::Redirect => "The redirect could not be followed.".to_owned(),
        WebErrorCode::Unavailable | WebErrorCode::Ambiguous => {
            "Web fetch is unavailable because no web provider is configured.".to_owned()
        }
        WebErrorCode::Cancelled => "The fetch was cancelled.".to_owned(),
        WebErrorCode::ConfiguredProviderMissing | WebErrorCode::ConfiguredProviderUnavailable => {
            format!("Web fetch is misconfigured: {}", error.message)
        }
        WebErrorCode::Provider => "The web provider failed to fetch the URL.".to_owned(),
    }
}
