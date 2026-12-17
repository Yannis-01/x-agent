//! HTTP projection for the public `hooks.list` endpoint.

use agent_plugin_http::{ApiError, HttpRegistrar, Json, Method, Query};
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::{HookEventMetadata, HookInfo, HookSourceKind};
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
    hooks
        .0
        .prepare_settings(&cwd, &session_id)
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?;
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
    let event_metadata = event_metadata_json(&catalog);
    let hook_events: Vec<&str> = catalog
        .iter()
        .map(|metadata| metadata.event.as_str())
        .collect();
    Ok(Json(
        json!({"success": true, "hooksDisabled": disabled, "events": events, "hookEvents": hook_events, "eventMetadata": event_metadata, "total": entries.len()}),
    ))
}

fn entry_json(entry: &HookInfo) -> Value {
    let mut value = Map::new();
    value.insert("event".into(), json!(entry.event));
    value.insert("config".into(), entry.config.clone());
    value.insert(
        "source".into(),
        json!(source_name(entry.source, &entry.origin_id)),
    );
    value.insert("id".into(), json!(entry.id));
    value.insert("handlerType".into(), json!(entry.handler_type));
    value.insert("originId".into(), json!(entry.origin_id));
    value.insert("enabled".into(), json!(entry.enabled));
    value.insert("triggerAvailable".into(), json!(entry.trigger_available));
    if let Some(matcher) = &entry.matcher {
        value.insert("matcher".into(), json!(matcher));
    }
    if let Some(plugin_name) = &entry.plugin_name {
        value.insert("pluginName".into(), json!(plugin_name));
    }
    if let Some(reason) = &entry.unavailable_reason {
        value.insert("unavailableReason".into(), json!(reason));
    }
    Value::Object(value)
}

/// Event catalogue for `hooks.list`. Display text stays empty on purpose:
/// clients own the localized catalogue and only override non-empty remote
/// text, while `matcherField` tells them which input field a matcher applies
/// to. Events without a matcher field omit it instead of sending null.
fn event_metadata_json(catalog: &[HookEventMetadata]) -> Vec<Value> {
    catalog
        .iter()
        .map(|metadata| {
            let mut entry = Map::new();
            entry.insert("event".into(), json!(metadata.event));
            entry.insert("summary".into(), Value::String(String::new()));
            entry.insert("description".into(), Value::String(String::new()));
            if let Some(field) = crate::config::snapshot::match_field(&metadata.event) {
                entry.insert("matcherField".into(), json!(field));
            }
            Value::Object(entry)
        })
        .collect()
}

fn source_name(source: HookSourceKind, origin_id: &str) -> &'static str {
    match source {
        HookSourceKind::Settings => {
            if origin_id.starts_with("settings:Additional:") {
                "additionalSettings"
            } else if origin_id.starts_with("settings:Project:") {
                "projectSettings"
            } else if origin_id.starts_with("settings:Local:") {
                "localSettings"
            } else {
                "userSettings"
            }
        }
        HookSourceKind::Plugin => "pluginHook",
        HookSourceKind::Frontmatter => "sessionHook",
        HookSourceKind::Builtin => "builtinHook",
        HookSourceKind::Session => "sessionHook",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin_http.rs"]
mod tests;
