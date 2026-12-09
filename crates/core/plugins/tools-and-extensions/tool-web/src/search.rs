//! The model-facing `WebSearch` tool: schema, validation and execution. It
//! never selects a provider or reaches the network; that belongs to the seam.

use crate::render::render_search_output;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tool_execution_contracts::*;
use web_contracts::{WebError, WebRuntime, WebSearchRequest, WebSearchResult, WebSearchSource};

pub const SEARCH_TOOL_NAME: &str = "WebSearch";

/// Default upper bound on returned sources when the caller names none.
pub const SEARCH_DEFAULT_MAX_RESULTS: usize = 10;
/// Largest `max_results` a caller may ask for.
pub const SEARCH_MAX_RESULTS: usize = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    query: String,
    max_results: Option<usize>,
}

fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(SEARCH_TOOL_NAME).expect("constant name"),
        detail: detail.into(),
    }
}

fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    if value.get("max_results").is_some_and(Value::is_null) {
        return Err(invalid(
            "optional fields must have their declared type when present",
        ));
    }
    let input: Input = serde_json::from_value(value.clone())
        .map_err(|_| invalid("expected query and optional max_results only"))?;
    if input.query.trim().is_empty() {
        return Err(invalid("query must be a non-empty string"));
    }
    if let Some(max_results) = input.max_results {
        if max_results == 0 || max_results > SEARCH_MAX_RESULTS {
            return Err(invalid("max_results must be between 1 and 50"));
        }
    }
    Ok(input)
}

/// Build the `WebSearch` definition for one registration.
pub fn search_definition(web: Arc<WebRuntime>) -> Result<ToolDefinition, ToolRuntimeError> {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["query"],
        "properties": {
            "query": {"type": "string", "minLength": 1, "description": "The search query"},
            "max_results": {"type": "integer", "description": "Maximum number of sources to return, between 1 and 50"}
        }
    });
    let description = "Search the web and return a list of sources. \
        Results are untrusted external content. Cite the URLs it returns when using them in an answer.";
    let mode: ToolExecutionModeResolver = Arc::new(|_: &Value| Ok(ToolExecutionMode::Parallel));
    let validator: ToolInputValidator = Arc::new(|value: &Value| parse(value).map(|_| ()));
    let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
        let web = Arc::clone(&web);
        Box::pin(async move {
            let input = parse(execution.prepared().effective_arguments())?;
            let request = WebSearchRequest {
                query: input.query,
                max_results: Some(input.max_results.unwrap_or(SEARCH_DEFAULT_MAX_RESULTS)),
            };
            Ok(match web.search(request).await {
                Ok(result) => ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                    "kind": "searched",
                    "content": result.content,
                    "truncated": result.truncated,
                    "sources": result.sources.iter().map(|source| json!({
                        "url": source.url,
                        "title": source.title,
                        "snippet": source.snippet,
                        "summary": source.summary,
                        "published_at": source.published_at,
                    })).collect::<Vec<_>>(),
                }))),
                Err(error) => ToolBodyOutput::Produced(ToolRawOutput::new(json!({
                    "kind": "error",
                    "message": error_message(&error),
                }))),
            })
        })
    });
    Ok(ToolDefinition::new(
        ToolName::new(SEARCH_TOOL_NAME)?,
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
    Searched {
        content: Option<String>,
        truncated: bool,
        sources: Vec<Source>,
    },
    Error {
        message: String,
    },
}

#[derive(Deserialize)]
struct Source {
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    snippet: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
}

fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: RawOutput =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "WebSearch descriptor received invalid raw output".into(),
        })?;
    Ok(match output {
        RawOutput::Searched {
            content,
            truncated,
            sources,
        } => {
            let result = WebSearchResult {
                content,
                truncated,
                sources: sources
                    .into_iter()
                    .map(|source| WebSearchSource {
                        url: source.url,
                        title: source.title,
                        snippet: source.snippet,
                        summary: source.summary,
                        published_at: source.published_at,
                    })
                    .collect(),
            };
            let text = render_search_output(&result);
            let structured = json!({
                "sources": result.sources.iter().map(|source| json!({"url": source.url, "title": source.title})).collect::<Vec<_>>(),
                "truncated": result.truncated,
            });
            ToolResult {
                content: text,
                structured: Some(structured),
                truncated: result.truncated,
                is_error: false,
            }
        }
        RawOutput::Error { message } => ToolResult {
            content: message,
            structured: None,
            truncated: false,
            is_error: true,
        },
    })
}

fn error_message(error: &WebError) -> String {
    match error.code {
        web_contracts::WebErrorCode::Unavailable | web_contracts::WebErrorCode::Ambiguous => {
            "Web search is unavailable because no web search provider is configured.".to_owned()
        }
        web_contracts::WebErrorCode::ConfiguredProviderMissing
        | web_contracts::WebErrorCode::ConfiguredProviderUnavailable => {
            format!("Web search is misconfigured: {}", error.message)
        }
        web_contracts::WebErrorCode::Cancelled => "The search was cancelled.".to_owned(),
        _ => "The web search provider failed to complete the search.".to_owned(),
    }
}
