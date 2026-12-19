//! `session-worktree` HTTP endpoint: `POST /api/v2/worktree/exit`.

use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Query};
use axum::http::StatusCode;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::SessionId;
use core_wire::requests::worktree::{WorktreeExitBody, WorktreeExitBodyAction};
use core_wire::responses::worktree::{WorktreeExitResponse, WorktreeExitResponseAction};
use serde::Deserialize;
use std::io;
use std::sync::Arc;

use crate::codeagent::session_worktree::SessionWorktreeManager;
use context_management_contracts::session::session_worktree::{WorktreeError, WorktreeExitAction};

const ROUTE: &str = "/api/v2/worktree/exit";

#[derive(Debug, Default, Deserialize)]
pub(super) struct WorktreeExitQuery {
    #[serde(default)]
    pub session_id: Option<String>,
}

pub(super) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    manager: Arc<SessionWorktreeManager>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, ROUTE, {
        move |Query(query): Query<WorktreeExitQuery>, Json(body): Json<WorktreeExitBody>| {
            let manager = Arc::clone(&manager);
            async move { handle_exit(&manager, query.session_id, body).await }
        }
    })?;
    Ok(())
}

async fn handle_exit(
    manager: &SessionWorktreeManager,
    session_id: Option<String>,
    body: WorktreeExitBody,
) -> Result<Json<WorktreeExitResponse>, ApiError> {
    let target_session = match session_id.filter(|s| !s.trim().is_empty()) {
        Some(sid) => SessionId::from(sid),
        None => {
            let active = manager.active_session_ids();
            match active.len() {
                0 => {
                    return Err(map_worktree_error(WorktreeError::NoActiveWorktree));
                }
                1 => active.into_iter().next().expect("one active session"),
                _ => {
                    return Err(ApiError::invalid_request(
                        "worktree.ambiguous_session",
                        "multiple active worktree sessions; specify session_id query parameter",
                    ));
                }
            }
        }
    };

    let action = match body.action {
        WorktreeExitBodyAction::Keep => WorktreeExitAction::Keep,
        WorktreeExitBodyAction::Remove => WorktreeExitAction::Remove,
    };
    let discard = body.discard_changes.unwrap_or(false);
    let resp = manager
        .exit_worktree(&target_session, action, discard)
        .await
        .map_err(map_worktree_error)?;

    Ok(Json(WorktreeExitResponse {
        action: match resp.action {
            WorktreeExitAction::Keep => WorktreeExitResponseAction::Keep,
            WorktreeExitAction::Remove => WorktreeExitResponseAction::Remove,
        },
        original_cwd: resp.original_cwd.to_string_lossy().into_owned(),
        worktree_path: resp.worktree_path.to_string_lossy().into_owned(),
        worktree_branch: resp.worktree_branch,
        tmux_session_name: resp.tmux_session_name,
        discarded_files: resp.discarded_files.map(f64::from),
        discarded_commits: resp.discarded_commits.map(f64::from),
        message: resp.message,
    }))
}

fn map_worktree_error(error: WorktreeError) -> ApiError {
    match error {
        WorktreeError::SessionNotFound => {
            ApiError::not_found("session.not_found", "session not found")
        }
        WorktreeError::NoActiveWorktree => {
            let api = ApiError::new(
                StatusCode::GONE,
                ApiErrorCode::ResourceGone,
                "no active worktree in session",
            )
            .expect("GONE is valid for ResourceGone");
            api.with_error_code("worktree.no_active_worktree")
        }
        WorktreeError::WriteConflict {
            changed_files,
            commits,
            worktree_branch,
        } => {
            let api = ApiError::new(
                StatusCode::CONFLICT,
                ApiErrorCode::WorkspaceWriteConflict,
                format!(
                    "worktree branch '{worktree_branch}' has {changed_files} changed file(s) and {commits} unpushed commit(s)"
                ),
            )
            .expect("CONFLICT is valid for WorkspaceWriteConflict");
            api.with_error_code("worktree.write_conflict")
        }
        WorktreeError::InvalidInput(msg) => {
            ApiError::invalid_request("worktree.invalid_input", msg)
        }
        WorktreeError::Unauthorized => ApiError::new(
            StatusCode::FORBIDDEN,
            ApiErrorCode::Forbidden,
            "unauthorized worktree access",
        )
        .expect("FORBIDDEN is valid for Forbidden"),
        WorktreeError::HookFailed(msg) | WorktreeError::Git(msg) | WorktreeError::Io(msg) => {
            ApiError::internal(msg)
        }
    }
}
