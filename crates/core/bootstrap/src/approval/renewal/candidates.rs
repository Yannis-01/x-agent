//! 原生操作者发现可续期候选。只复核持久证据，不进入调度器命令队列。

use super::{ApprovalError, is_runtime_approval_id, require_native_operator};
use crate::ServerState;
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_agent_runtime_v2::v1::agent_loop::{TurnCheckpoint, WaitingCheckpointBinding};
use serde::Deserialize;

pub(crate) const PATH: &str = "/api/v1/approvals/renewal-candidates";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CandidatesQuery {
    after: Option<String>,
}

pub(crate) async fn list(
    State(state): State<ServerState>,
    headers: HeaderMap,
    query: Result<Query<CandidatesQuery>, QueryRejection>,
) -> Response {
    if let Err(error) = require_native_operator(&state, &headers) {
        return error.into_response();
    }
    let Ok(Query(query)) = query else {
        return invalid_query();
    };
    if query
        .after
        .as_deref()
        .is_some_and(|value| value.trim().is_empty() || value.chars().any(char::is_control))
    {
        return invalid_query();
    }
    let Some(key) = state.reapprovals.discovery_key() else {
        return ApprovalError::Unavailable.into_response();
    };
    let page = tokio::task::spawn_blocking(move || {
        let store = state.runtime_approval().ok_or(ApprovalError::Unavailable)?;
        let page = store.renewal_candidates(query.after.as_deref(), &mut |id, checkpoint| {
            is_runtime_approval_id(id)
                && TurnCheckpoint::validate_renewal_candidate(
                    &key,
                    &checkpoint.sealed_json,
                    WaitingCheckpointBinding {
                        turn_id: &checkpoint.turn_id,
                        session_id: &checkpoint.session_id,
                        workspace_id: &checkpoint.workspace_id,
                        subject_id: &checkpoint.owner_id,
                        waiting_version: checkpoint.waiting_version,
                    },
                    id,
                )
                .is_ok()
        })?;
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
