//! HTTP projection for the public `hooks.list` endpoint.

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Query};
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::{HookInfo, HookSourceKind};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{io, path::PathBuf, sync::Arc};

/// OpenAPI `hooks.list` is exposed under the v2 API prefix.
pub(crate) const HOOKS: &str = "/api/v2/hooks";

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HooksQuery {
    directory: Option<String>,
    session_id: Option<String>,
}

pub(crate) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &HttpRegistrar,
    hooks: Arc<CodeAgentHooksService>,
) -> io::Result<()> {
    http.register(
        ctx,
        Method::GET,
        HOOKS,
        move |Query(query): Query<HooksQuery>| {
            let hooks = hooks.clone();
            async move { list(&hooks, query).await }
        },
    )
}

async fn list(hooks: &CodeAgentHooksService, query: HooksQuery) -> Result<Json<Value>, ApiError> {
    let cwd = query
        .directory
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .ok_or_else(|| ApiError::internal("current directory unavailable"))?;
    let session_id = query.session_id.unwrap_or_default();
    let entries = hooks
        .0
        .list(&cwd, &session_id)
        .map_err(|error| ApiError::internal(error.to_string()))?;
    let disabled = hooks
        .0
        .hooks_disabled(&cwd, &session_id)
        .map_err(|error| ApiError::internal(error.to_string()))?;
    let catalog = hooks.0.event_catalog();
    let mut events = Map::new();
    for entry in &entries {
        events
            .entry(entry.event.clone())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("hook event group is an array")
            .push(entry_json(entry));
    }
    let event_metadata: Vec<Value> = catalog.iter().map(|metadata| json!({"event": metadata.event, "summary": metadata.event, "description": metadata.event, "matcherField": null, "matcherValues": null})).collect();
    let hook_events: Vec<&str> = catalog
        .iter()
        .map(|metadata| metadata.event.as_str())
        .collect();
    Ok(Json(
        json!({"success": true, "hooksDisabled": disabled, "events": events, "hookEvents": hook_events, "eventMetadata": event_metadata, "total": entries.len()}),
    ))
}

fn entry_json(entry: &HookInfo) -> Value {
    json!({"event": entry.event, "config": entry.config, "source": source_name(entry.source), "matcher": entry.matcher, "pluginName": entry.plugin_name, "id": entry.id, "handlerType": entry.handler_type, "originId": entry.origin_id, "enabled": entry.enabled, "triggerAvailable": entry.trigger_available, "unavailableReason": entry.unavailable_reason})
}

fn source_name(source: HookSourceKind) -> &'static str {
    match source {
        HookSourceKind::Settings => "userSettings",
        HookSourceKind::Plugin => "pluginHook",
        HookSourceKind::Frontmatter => "sessionHook",
        HookSourceKind::Builtin => "builtinHook",
        HookSourceKind::Session => "sessionHook",
    }
}
