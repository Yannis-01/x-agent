//! HTTP boundary for the approval renewal commands and candidate discovery.

use super::ApprovalHttpBackend;
use crate::plugin::approval::{
    decision::{ApprovalHttpError as ApprovalError, is_runtime_approval_id},
    renewal::{Renewal, RenewalInput, renewal_candidates, valid_request_key},
};
use agent_plugin_http::{Json, Path, Query};
use authorization_and_approval_contracts::{ApprovalRenewalReceipt, StoredApprovalCheckpoint};
use axum::{
    extract::{FromRequest, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::{future::Future, sync::Arc};

/// Host capabilities needed for renewal. Each discovery request acquires one verifier.
pub trait RenewalHttpBackend: ApprovalHttpBackend {
    fn require_operator(&self, headers: &HeaderMap) -> Result<(), ApprovalError>;
    fn candidate_verifier(
        &self,
    ) -> Option<impl FnMut(&str, &StoredApprovalCheckpoint) -> bool + Send + 'static>;
    fn submit_renewal(
        &self,
        command: Renewal,
    ) -> impl Future<Output = Result<ApprovalRenewalReceipt, ApprovalError>> + Send;
}

/// `X` supplies the host's write body limits, decoding errors, and shutdown handling.
pub fn renewal_routes<B, X>(backend: Arc<B>) -> agent_plugin_http::HostRoutes
where
    B: RenewalHttpBackend,
    X: FromRequest<Arc<B>> + Into<RenewalInput> + Send + 'static,
{
    agent_plugin_http::HostRoutes::new()
        .route(
            "/api/v1/approvals/{approval_id}/renew",
            agent_plugin_http::HostMethod::post(request::<B, X>),
        )
        .route(
            CANDIDATES_PATH,
            agent_plugin_http::HostMethod::get(list::<B>),
        )
        .with_state(backend)
}

async fn request<B: RenewalHttpBackend, X: Into<RenewalInput>>(
    State(backend): State<Arc<B>>,
    Path(previous_approval_id): Path<String>,
    headers: HeaderMap,
    input: X,
) -> Response {
    if let Err(error) = require_native_operator(backend.as_ref(), &headers) {
        return error.into_response();
    }
    let input = input.into();
    if !is_runtime_approval_id(&previous_approval_id) {
        return ApprovalError::NotFound.into_response();
    }
    if !valid_request_key(&input.request_id)
        || !valid_request_key(&input.idempotency_key)
        || input.turn_state_version < 0
    {
        return ApprovalError::Validation("invalid approval renewal request", None).into_response();
    }
    let result = authorized_request(
        &backend,
        Renewal {
            previous_approval_id,
            input,
        },
    )
    .await;
    match result {
        Ok(receipt) => (StatusCode::ACCEPTED, Json(receipt)).into_response(),
        Err(error) => error.into_response(),
    }
}

fn require_native_operator(
    backend: &impl RenewalHttpBackend,
    headers: &HeaderMap,
) -> Result<(), ApprovalError> {
    if headers.contains_key(axum::http::header::ORIGIN)
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
    {
        return Err(ApprovalError::Launcher(
            StatusCode::FORBIDDEN,
            "a native approval operator is required",
        ));
    }
    backend.require_operator(headers)
}

async fn authorized_request(
    backend: &Arc<impl RenewalHttpBackend>,
    command: Renewal,
) -> Result<ApprovalRenewalReceipt, ApprovalError> {
    let owner = backend.clone();
    let (command, receipt) = tokio::task::spawn_blocking(move || {
        let store = owner.store().ok_or(ApprovalError::Unavailable)?;
        let receipt = store.replay_renewal(&command.as_record())?;
        Ok::<_, ApprovalError>((command, receipt))
    })
    .await
    .map_err(|_| ApprovalError::Unavailable)??;
    if let Some(receipt) = receipt {
        return Ok(receipt);
    }
    backend.submit_renewal(command).await
}

pub const CANDIDATES_PATH: &str = "/api/v1/approvals/renewal-candidates";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidatesQuery {
    after: Option<String>,
}

async fn list<B: RenewalHttpBackend>(
    State(backend): State<Arc<B>>,
    headers: HeaderMap,
    query: Result<Query<CandidatesQuery>, Response>,
) -> Response {
    if let Err(error) = require_native_operator(backend.as_ref(), &headers) {
        return error.into_response();
    }
    let Query(query) = match query {
        Ok(value) => value,
        Err(response) => return response,
    };
    if query
        .after
        .as_deref()
        .is_some_and(|value| value.trim().is_empty() || value.chars().any(char::is_control))
    {
        return invalid_query();
    }
    let Some(mut verify) = backend.candidate_verifier() else {
        return ApprovalError::Unavailable.into_response();
    };
    let page = tokio::task::spawn_blocking(move || {
        let store = backend.store().ok_or(ApprovalError::Unavailable)?;
        let page = renewal_candidates(store, query.after.as_deref(), &mut verify)?;
        Ok::<_, ApprovalError>(page)
    })
    .await;
    match page {
        Ok(Ok(page)) => ([(header::CACHE_CONTROL, "no-store")], Json(page)).into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => ApprovalError::Unavailable.into_response(),
    }
}

fn invalid_query() -> Response {
    ApprovalError::Validation("invalid renewal candidate cursor", None).into_response()
}
