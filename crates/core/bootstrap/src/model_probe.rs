//! Connectivity tests use the same route, adapter, and transport as a real model call.

use crate::{
    ServerState, device_credentials::TokenScope, model_http::authorize_model_catalog_scope,
    model_inference::ScopedModelRuntime,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use core_contracts::{CallContext, CancellationToken};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallParams, CallPurpose, ContentBlock, LlmRuntimeApi,
    MessageContent, ModelTargetOptions, PrepareCallOptions, Role,
};
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, Instant};

pub(crate) const PROBE_PATH: &str = "/api/v1/model-providers/{provider_id}/test";
pub(crate) const MODELS_PATH: &str = "/api/v1/models";
const DEFAULT_PROBE_TOKEN_BUDGET: u32 = 16;
const MAX_PROBE_TOKEN_BUDGET: u32 = 256;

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
    let started = Instant::now();
    let mut context = CallContext::new(
        "provider-probe".into(),
        "provider-probe".into(),
        started + Duration::from_secs(30),
        owner.unwrap_or_else(|| "local-user".into()).into(),
    );
    if let Some(scope) = &scope {
        context.workspace_id = scope.workspace_id.clone().map(Into::into);
    }
    let runtime = ScopedModelRuntime::for_catalog(catalog, None, scope.as_ref(), context);
    let Ok(prepared) = runtime
        .prepare_call(
            Some(PrepareCallOptions {
                target: Some(ModelTargetOptions {
                    route: Some(provider_id),
                    model_id: Some(model_id),
                }),
                controls: None,
            }),
            None,
        )
        .await
    else {
        return failed("model is unavailable");
    };
    let mut params = CallParams::default();
    // 推理模型可能先消耗输出额度进行思考。使用已声明的模型上限，同时限制探测用量。
    params.max_tokens = Some(
        prepared
            .model_info
            .capabilities
            .max_output_tokens
            .map_or(DEFAULT_PROBE_TOKEN_BUDGET, |limit| {
                limit.min(MAX_PROBE_TOKEN_BUDGET)
            }),
    );
    let reply = prepared
        .complete(AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text("Say 'Hello!' in exactly one word.".into()),
            }],
            system: Vec::new(),
            tools: Vec::new(),
            params,
            metadata: Default::default(),
            purpose: CallPurpose::Probe,
            budget: None,
            task_budget: None,
            signal: CancellationToken::new(),
        })
        .await;
    match reply {
        Ok(reply) => match reply.content.as_slice() {
            [ContentBlock::Text { text, .. }] if !text.trim().is_empty() => report(json!({
                "ok": true,
                "text": text.trim(),
                "elapsed_ms": started.elapsed().as_millis() as u64,
            })),
            _ => failed("model returned no text"),
        },
        Err(error) => {
            let public = error.into_kernel_failure().to_public_error();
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
