//! Connectivity tests use the same route, adapter, and transport as a real model call.

use crate::{
    ServerState, device_credentials::TokenScope, model_http::ModelHttpError,
    model_scope::authorize_model_catalog_scope,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_model_custom::{ProbeError, ProbeReply};
use core_contracts::CallContext;
use serde::Deserialize;
use serde_json::json;

pub(crate) const PROBE_PATH: &str = "/api/v1/model-providers/{provider_id}/test";
pub(crate) const MODELS_PATH: &str = "/api/v1/models";

#[cfg(test)]
#[path = "../tests/unit/model_probe.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProbeQuery {
    workspace: Option<String>,
    directory: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeRequest {
    #[serde(alias = "model_id")]
    model: Option<String>,
}

pub(crate) async fn test_provider(
    State(state): State<ServerState>,
    Path(provider_id): Path<String>,
    Query(query): Query<ProbeQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let authorization = state.clone();
    let validated = tokio::task::spawn_blocking(move || {
        let identity = authorization
            .identify(&headers, TokenScope::ProvidersWrite)
            .ok_or_else(|| StatusCode::UNAUTHORIZED.into_response())?;
        let owner = identity.session_owner().map(str::to_owned);
        let scope = authorize_model_catalog_scope(
            &authorization,
            owner.as_deref(),
            query.workspace.as_deref(),
            query.directory.as_deref(),
        )
        .map_err(ModelHttpError::from)
        .map_err(IntoResponse::into_response)?;
        Ok::<_, Response>((owner, scope))
    })
    .await;
    let (owner, scope) = match validated {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return error,
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    let request = if body.is_empty() {
        ProbeRequest::default()
    } else {
        match serde_json::from_slice::<ProbeRequest>(&body) {
            Ok(request) => request,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        }
    };
    let (Some(custom), Some(catalog), Some(llm)) = (
        &state.active_custom_models,
        state.model_catalog(),
        state.llm_runtime_service(),
    ) else {
        return failed("custom model service is unavailable");
    };
    let reply = custom
        .probe(
            provider_id,
            request.model,
            || match &scope {
                Some(scope) => catalog.providers_for(scope),
                None => catalog.providers(),
            },
            |deadline| {
                let subject = owner
                    .as_deref()
                    .or_else(|| scope.as_ref().map(|scope| scope.owner_id.as_str()))
                    .unwrap_or("local-user");
                let mut context = CallContext::new(
                    "provider-probe".into(),
                    "provider-probe".into(),
                    deadline,
                    subject.into(),
                );
                if let Some(scope) = &scope {
                    context.workspace_id = scope.workspace_id.clone().map(Into::into);
                }
                llm.bind(context, scope.as_ref())
            },
            |provider_id| {
                state
                    .model_provider_management
                    .as_ref()
                    .map_or("provider_unavailable", |management| {
                        management.probe_unavailable_reason(scope.as_ref(), provider_id)
                    })
            },
        )
        .await;
    match reply {
        Ok(ProbeReply { text, elapsed_ms }) => report(json!({
            "ok": true,
            "text": text,
            "elapsed_ms": elapsed_ms,
        })),
        Err(ProbeError::InvalidModel) => StatusCode::BAD_REQUEST.into_response(),
        Err(ProbeError::Failed(reason)) => failed(reason),
        Err(ProbeError::CallFailed(public)) => report(json!({
            "ok": false,
            "reason": format!("Test failed: {}", public.code),
            "error": public,
        })),
    }
}

fn failed(reason: &str) -> Response {
    report(json!({"ok": false, "reason": format!("Test failed: {reason}")}))
}

fn report(value: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}
