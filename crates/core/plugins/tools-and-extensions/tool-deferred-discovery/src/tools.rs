//! The `ToolSearch` and `ExecuteTool` definitions.
//!
//! Both tools are always visible (never deferred themselves). `ToolSearch`
//! indexes the deferred registrations visible to the caller, returns hits with
//! their schemas, and records the hits in both the plugin's session ledger and
//! the runtime's explicit session discovery set. `ExecuteTool` checks the ledger
//! before forwarding through the typed gateway so the target re-enters the full
//! guard chain.

use crate::{
    index::{DEFAULT_MIN_SCORE, IndexEntry, ToolIndex},
    ledger::DiscoveryLedger,
    model::*,
};
use codeagent_plugin_tool_runtime::ToolSessionDiscoveryService;
use core_contracts::{SessionId, ToolCallId};
use std::{collections::BTreeSet, sync::Arc};
use tool_execution_contracts::{
    ToolBodyOutput, ToolCall, ToolCallContext, ToolDefinition, ToolEffect, ToolExecution,
    ToolExecutionMode, ToolGateway, ToolName, ToolRawOutput, ToolResult, ToolRuntimeError,
    ToolRuntimeService,
};

/// Everything the two tools close over.
pub struct Tools {
    pub discovery: Arc<ToolSessionDiscoveryService>,
    pub gateway: Arc<ToolRuntimeService>,
    pub ledger: Arc<DiscoveryLedger>,
}

impl Tools {
    /// Deferred tools visible to one caller, indexed for retrieval.
    fn index(
        &self,
        access: &tool_execution_contracts::ToolAccessPolicy,
    ) -> Result<ToolIndex, ToolRuntimeError> {
        let entries = self
            .discovery
            .deferred(access)?
            .into_iter()
            .map(|tool| IndexEntry {
                name: tool.info.schema.name.to_string(),
                description: tool.info.schema.description.clone(),
                search_hint: tool.presentation.search_hint.clone(),
                schema: tool.info.schema.input_schema.clone(),
                schema_text: tool.info.schema.input_schema.to_string(),
            })
            .collect();
        Ok(ToolIndex::new(entries))
    }
}

fn session_of(context: &ToolCallContext) -> Option<SessionId> {
    context.request().session_id.clone()
}

fn raw_output(value: serde_json::Value) -> Result<ToolBodyOutput, ToolRuntimeError> {
    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(value)))
}

fn text_output_descriptor() -> tool_execution_contracts::ToolOutputDescriptor {
    Arc::new(|raw: &ToolRawOutput| {
        let body = serde_json::to_string(raw.value()).unwrap_or_else(|_| "{}".into());
        let (content, truncated) = if body.chars().count() > MAX_RESULT_SIZE_CHARS {
            let boundary = body
                .char_indices()
                .map(|(index, _)| index)
                .nth(MAX_RESULT_SIZE_CHARS)
                .unwrap_or(body.len());
            (body[..boundary].to_owned(), true)
        } else {
            (body, false)
        };
        Ok(ToolResult {
            content,
            structured: Some(raw.value().clone()),
            truncated,
            is_error: false,
        })
    })
}

/// Build the always-visible `ToolSearch` definition.
pub fn tool_search_definition(tools: Arc<Tools>) -> Result<ToolDefinition, ToolRuntimeError> {
    let captured = tools.clone();
    let executor: tool_execution_contracts::ToolExecutor =
        Arc::new(move |execution: ToolExecution| {
            let tools = captured.clone();
            Box::pin(async move {
                let prepared = execution.prepared();
                let input =
                    ToolSearchInput::parse(prepared.effective_arguments()).ok_or_else(|| {
                        ToolRuntimeError::InvalidInput {
                            name: ToolName::new(TOOL_SEARCH_NAME).expect("valid tool name"),
                            detail: "query must be a non-empty string".into(),
                        }
                    })?;
                let context = prepared.context();
                let index = tools.index(context.access())?;
                let hits = index.search(&input.query, DEFAULT_MIN_SCORE, input.max_results);
                let mut matches = Vec::new();
                let mut discovery = Vec::new();
                let mut schemas = std::collections::BTreeMap::new();
                for hit in &hits {
                    let Some(entry) = index.find(&hit.name) else {
                        continue;
                    };
                    matches.push(entry.name.clone());
                    discovery.push(DiscoveryHit {
                        name: entry.name.clone(),
                        description: entry.description.clone(),
                        search_hint: entry.search_hint.clone(),
                        score: hit.score,
                    });
                    schemas.insert(entry.name.clone(), entry.schema.clone());
                }
                // Register hits for this session: the plugin ledger gates
                // ExecuteTool, and the runtime's explicit discovery set lights the
                // tools up in this session's schema projection.
                if let Some(session) = session_of(context) {
                    tools.ledger.register(&session, matches.iter().cloned());
                    let names: BTreeSet<ToolName> = matches
                        .iter()
                        .filter_map(|name| ToolName::new(name.clone()).ok())
                        .collect();
                    if !names.is_empty() {
                        let _ = tools.discovery.discover_for_session(
                            &session,
                            &names,
                            context.access(),
                        );
                    }
                }
                let result = ToolSearchResult {
                    matches,
                    query: input.query,
                    total_deferred_tools: index.len(),
                    pending_mcp_servers: None,
                    discovery,
                    schemas,
                };
                raw_output(result.to_value())
            })
        });
    let definition = ToolDefinition::new(
        ToolName::new(TOOL_SEARCH_NAME)?,
        TOOL_SEARCH_DESCRIPTION,
        tool_search_input_schema(),
        Vec::new(),
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        executor,
        text_output_descriptor(),
    )?
    .with_effect(ToolEffect::ReadOnly);
    Ok(definition)
}

/// Build the always-visible `ExecuteTool` definition.
pub fn execute_tool_definition(tools: Arc<Tools>) -> Result<ToolDefinition, ToolRuntimeError> {
    let captured = tools.clone();
    let executor: tool_execution_contracts::ToolExecutor =
        Arc::new(move |execution: ToolExecution| {
            let tools = captured.clone();
            Box::pin(async move { execute_target(&tools, execution).await })
        });
    Ok(ToolDefinition::new(
        ToolName::new(EXECUTE_TOOL_NAME)?,
        EXECUTE_TOOL_DESCRIPTION,
        execute_tool_input_schema(),
        Vec::new(),
        // Delegation is serialized: the target's own mode decides parallelism.
        Some(Arc::new(|_| Ok(ToolExecutionMode::Exclusive))),
        executor,
        text_output_descriptor(),
    )?)
}

/// Messages returned as `result = null` for the three usage refusals.
pub const NOT_FOUND_MESSAGE: &str = "Tool not found. Use ToolSearch to discover available tools.";
pub const SELF_EXECUTION_MESSAGE: &str =
    "ExecuteTool cannot execute itself. Call a tool that ToolSearch returned.";
pub const TOOL_SEARCH_REDIRECT_MESSAGE: &str =
    "Call ToolSearch directly; its discovery results only take effect on a direct call.";
/// The target tool has not been discovered in this session.
pub const NOT_DISCOVERED_MESSAGE: &str =
    "Tool has not been discovered in this session. Call ToolSearch first.";

fn refusal(message: &str, tool_name: &str) -> Result<ToolBodyOutput, ToolRuntimeError> {
    raw_output(serde_json::json!({
        "result": null,
        "tool_name": tool_name,
        "message": message,
    }))
}

/// Separator between the outer call id and the target tool name.
const FORWARDED_CALL_ID_SEPARATOR: &str = "->";

/// The call id of the call `ExecuteTool` forwards to a target tool.
///
/// The forwarded call is a second call that goes through the guard chain on its
/// own, so it must not reuse the id of the outer `ExecuteTool` call: approval
/// requests are keyed by call id, and a target asking for approval under the
/// outer id is taken for a conflicting repeat of the outer request. The id is
/// derived from the outer id and the target name, which keeps it distinct from
/// the outer call, distinct between targets and stable when the outer call is
/// retried.
pub fn forwarded_call_id(outer: &str, tool_name: &str) -> ToolCallId {
    ToolCallId::new(format!("{outer}{FORWARDED_CALL_ID_SEPARATOR}{tool_name}"))
}

async fn execute_target(
    tools: &Tools,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let prepared = execution.prepared();
    let input = ExecuteToolInput::parse(prepared.effective_arguments()).ok_or_else(|| {
        ToolRuntimeError::InvalidInput {
            name: ToolName::new(EXECUTE_TOOL_NAME).expect("valid tool name"),
            detail: "tool_name must be a string and params an object".into(),
        }
    })?;
    let context = prepared.context().clone();
    if input.tool_name == EXECUTE_TOOL_NAME {
        return refusal(SELF_EXECUTION_MESSAGE, &input.tool_name);
    }
    if input.tool_name == TOOL_SEARCH_NAME {
        return refusal(TOOL_SEARCH_REDIRECT_MESSAGE, &input.tool_name);
    }
    let Some(session) = session_of(&context) else {
        return refusal(NOT_FOUND_MESSAGE, &input.tool_name);
    };
    if !tools.ledger.contains(&session, &input.tool_name) {
        return refusal(NOT_DISCOVERED_MESSAGE, &input.tool_name);
    }
    let name = match ToolName::new(input.tool_name.clone()) {
        Ok(name) => name,
        Err(_) => return refusal(NOT_FOUND_MESSAGE, &input.tool_name),
    };
    let call = ToolCall {
        call_id: forwarded_call_id(prepared.call().call_id.as_str(), name.as_str()),
        name,
        arguments: input.params,
    };
    let outcome = match tools.gateway.prepare(call, context.clone()).await {
        Ok(tool_execution_contracts::ToolPreparation::Ready(prepared)) => {
            tools.gateway.invoke(prepared).await
        }
        Ok(tool_execution_contracts::ToolPreparation::Finished(settled)) => Ok(settled),
        Err(error) => Err(error),
    };
    match outcome {
        Ok(result) => match result.outcome() {
            Ok(tool_execution_contracts::ToolOutcome::Completed(result)) => {
                raw_output(serde_json::json!({
                    "result": result.structured.clone().unwrap_or(serde_json::Value::String(result.content.clone())),
                    "tool_name": input.tool_name,
                }))
            }
            Ok(tool_execution_contracts::ToolOutcome::Denied { reason, code }) => {
                raw_output(serde_json::json!({
                    "result": null,
                    "tool_name": input.tool_name,
                    "errorText": reason,
                    "errorCode": code,
                }))
            }
            Ok(tool_execution_contracts::ToolOutcome::Deferred { reason }) => {
                raw_output(serde_json::json!({
                    "result": null,
                    "tool_name": input.tool_name,
                    "deferred": true,
                    "errorText": reason,
                    "errorCode": "tool_deferred",
                }))
            }
            Err(error) => raw_output(serde_json::json!({
                "result": null,
                "tool_name": input.tool_name,
                "errorText": error.to_string(),
            })),
        },
        Err(error) => raw_output(serde_json::json!({
            "result": null,
            "tool_name": input.tool_name,
            "errorText": error.to_string(),
        })),
    }
}

#[cfg(test)]
#[path = "../tests/unit/tools/tests.rs"]
mod tests;
