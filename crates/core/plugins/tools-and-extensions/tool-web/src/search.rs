//! The model-facing `WebSearch` tool: schema, validation and execution. It
//! never selects a provider or reaches the network; that belongs to the seam.

use crate::render::render_search_output;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tool_execution_contracts::*;
use web_contracts::{WebError, WebRuntime, WebSearchRequest, WebSearchResult, WebSearchSource};

pub const SEARCH_TOOL_NAME: &str = "WebSearch";

/// Build the model-visible description. The current month and year are
/// resolved when the definition is built so queries for recent information
/// carry the right year.
pub fn search_description(month_year: &str) -> String {
    format!(
        "- Search the web through the configured search backend\n\
         - Up-to-date information is delivered for current events and recent data\n\
         - Results are formatted as blocks containing markdown hyperlinks for links\n\
         - Use this tool when information beyond the assistant's knowledge cutoff is needed\n\n\
         CRITICAL REQUIREMENT - the following must be adhered to:\n\
         - After the user's question is answered, a \"Sources:\" section must be appended to the response\n\
         - All relevant URLs from the search results must be listed in the Sources section as markdown hyperlinks: [Title](URL)\n\
         - Sources must not be omitted from the response; this is mandatory\n\
         - Example format:\n\n\
             [Your answer here]\n\n\
             Sources:\n\
             - [Source Title 1](https://example.com/1)\n\
             - [Source Title 2](https://example.com/2)\n\n\
         Usage notes:\n\
         - Domain filtering can be passed to the configured search backend\n\
         - Search availability depends on the local environment configuration\n\
         - Search result quality depends on the configured backend\n\n\
         IMPORTANT - use the correct year in search queries:\n\
         - The current month is {month_year}. When recent information, documentation, or current events are searched for, this year must be used.\n\
         - Example: for \"latest React docs\", search for \"React documentation\" with the current year, not last year"
    )
}

/// The civil month and year of a Unix timestamp in UTC, as an English
/// `Month YYYY` string. `None` for dates outside the supported range.
pub fn month_year(unix_seconds: i64) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    // Days since 1970-01-01, floored so dates before the epoch stay correct.
    let days = unix_seconds.div_euclid(86_400);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (1..=12)
        .contains(&month)
        .then(|| format!("{} {year}", MONTHS[(month - 1) as usize]))
}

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
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or_default();
    let description = search_description(
        month_year(now)
            .as_deref()
            .unwrap_or("the month of the current date"),
    );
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

#[cfg(test)]
#[path = "../tests/unit/search.rs"]
mod tests;
