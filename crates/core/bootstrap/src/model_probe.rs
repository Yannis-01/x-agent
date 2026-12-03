//! Connectivity tests use the same route, adapter, and transport as a real model call.

use crate::{
    ServerState, device_credentials::TokenScope, model_http::authorize_model_catalog_scope,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use core_contracts::{CallContext, KernelMessage, KernelModelRequest, ModelAction, ModelRef};
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, Instant};

pub(crate) const PROBE_PATH: &str = "/api/v1/model-providers/{provider_id}/test";
pub(crate) const MODELS_PATH: &str = "/api/v1/models";
// The current kernel budget also caps reasoning tokens. Allow room for them
// while the prompt still requests only one visible word.
const PROBE_TOKEN_BUDGET: u64 = 256;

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
    let (Some(custom), Some(catalog)) = (&state.active_custom_models, state.model_catalog()) else {
        return failed("custom model service is unavailable");
    };
    let Some(_probe) = custom.try_probe() else {
        return failed("another connectivity test is in progress");
    };
    let providers = match &scope {
        Some(scope) => catalog.providers_for(scope),
        None => catalog.providers(),
    };
    let Some(provider) = providers
        .into_iter()
        .find(|provider| provider.id == provider_id)
    else {
        let reason = state
            .model_provider_management
            .as_ref()
            .map_or("provider_unavailable", |management| {
                management.probe_unavailable_reason(scope.as_ref(), &provider_id)
            });
        return failed(reason);
    };
    let model_id = request.model.unwrap_or(provider.default_model);
    if model_id.trim().is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let model = ModelRef {
        provider_id,
        model_id,
    };
    let started = Instant::now();
    let prepared = match &scope {
        Some(scope) => catalog.prepare_call_for(scope, &model),
        None => catalog.prepare_call(&model),
    };
    let Ok(mut prepared) = prepared else {
        return failed("model is unavailable");
    };
    let messages = [KernelMessage::User(
        "Say 'Hello!' in exactly one word.".into(),
    )];
    let mut context = CallContext::new(
        "provider-probe".into(),
        "provider-probe".into(),
        started + Duration::from_secs(30),
        owner.unwrap_or_else(|| "local-user".into()).into(),
    );
    if let Some(scope) = &scope {
        context.workspace_id = scope.workspace_id.clone().map(Into::into);
    }
    context.enforce_model_single_shot();
    let reply = prepared
        .complete(
            KernelModelRequest {
                messages: &messages,
                remaining_tokens: PROBE_TOKEN_BUDGET,
                remaining_cost_micros: 0,
            },
            context,
        )
        .await;
    match reply {
        Ok(reply) => match reply.action {
            ModelAction::Final(text) if !text.trim().is_empty() => report(json!({
                "ok": true,
                "text": text.trim(),
                "elapsed_ms": started.elapsed().as_millis() as u64,
            })),
            _ => failed("model returned no text"),
        },
        Err(error) => {
            let public = error.to_public_error();
            report(json!({
                "ok": false,
                "reason": format!("Test failed: {}", public.code),
                "error": public,
            }))
        }
    }
}

fn failed(reason: &str) -> Response {
    report(json!({"ok": false, "reason": format!("Test failed: {reason}")}))
}

fn report(value: serde_json::Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}
