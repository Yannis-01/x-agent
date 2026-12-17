//! Local handoff for paired devices. The activation is scoped to one host boot and
//! device credential. Work-item execution and ordinary recovery share a transaction.
use crate::{
    RequestIdentity, ServerState,
    device_credentials::{TokenScope, token_digest},
};
use agent_runtime_contracts::services::execution_and_scheduling::RecoveryError as Error;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use core_contracts::SessionId;
use core_runtime_services::recovery::WorkItemTurn;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(in crate::service) use core_bootstrap_recovery::{Journal, MutationLease};

struct Actor(String);

fn actor(state: &ServerState, headers: &HeaderMap) -> Result<Actor, StatusCode> {
    let Some(RequestIdentity::Device { owner_id, .. }) = state.identify(headers, TokenScope::Write)
    else {
        return Err(StatusCode::FORBIDDEN);
    };
    if owner_id != "local-user" {
        return Err(StatusCode::FORBIDDEN);
    }
    request_actor(headers)
}

fn request_actor(headers: &HeaderMap) -> Result<Actor, StatusCode> {
    let raw = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    Ok(Actor(token_digest(raw)))
}

fn error(e: Error) -> StatusCode {
    match e {
        Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Error::StaleAttempt => StatusCode::CONFLICT,
        _ => StatusCode::FORBIDDEN,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    title: String,
    source_session: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    session_id: String,
    revision: i64,
}

fn journal(state: &ServerState) -> Result<&Journal, StatusCode> {
    state
        .host
        .execution_recovery
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

async fn create(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Result<Json<Value>, StatusCode> {
    use context_management_contracts::session::CreateSessionParams;
    let actor = actor(&state, &headers)?;
    let journal = journal(&state)?;
    if input.title.trim().is_empty() || input.title.len() > 512 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let sessions = state
        .session_service()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    // Only a path already opened by the paired local account is eligible.
    // The host allocates a new ID, so the request can never claim another conversation.
    let cwd = sessions
        .api
        .get_cwd(&SessionId::from(input.source_session))
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let workspace = cwd.to_str().ok_or(StatusCode::BAD_REQUEST)?.to_owned();
    journal.check_actor("", "", &actor.0).map_err(error)?;
    let created = sessions
        .api
        .create_session(CreateSessionParams {
            cwd: Some(cwd),
            ..Default::default()
        })
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    journal
        .register_work_item(
            created.context.session_id.as_str(),
            &workspace,
            input.title.trim(),
            &actor.0,
        )
        .map(Json)
        .map_err(error)
}

async fn read(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let actor = actor(&state, &headers)?;
    let journal = journal(&state)?;
    // A restart may leave the dedicated session closed. Looking up the
    // revision neither reopens it nor reveals the previous activation.
    journal.check_actor("", "", &actor.0).map_err(error)?;
    journal
        .work_item_by_id(&id)
        .map_err(error)?
        .map(Json)
        .ok_or(StatusCode::FORBIDDEN)
}

async fn transfer(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<Transfer>,
) -> Result<Json<Value>, StatusCode> {
    let actor = actor(&state, &headers)?;
    let journal = journal(&state)?;
    journal.check_actor("", "", &actor.0).map_err(error)?;
    let sessions = state
        .session_service()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let sid = SessionId::from(input.session_id.as_str());
    if sessions.api.get_cwd(&sid).is_err() {
        let item = journal
            .work_item(input.session_id.as_str())
            .map_err(error)?
            .ok_or(StatusCode::FORBIDDEN)?;
        if item["id"].as_str() != Some(id.as_str())
            || item["revision"].as_i64() != Some(input.revision)
        {
            return Err(StatusCode::CONFLICT);
        }
        sessions
            .api
            .open_session(&sid, None, None)
            .await
            .map_err(|_| StatusCode::CONFLICT)?;
    }
    journal
        .transfer_work_item(&id, sid.as_str(), input.revision, &actor.0)
        .map(Json)
        .map_err(error)
}

pub(in crate::service) fn routes(state: ServerState) -> agent_plugin_http::HostRoutes {
    let (Some(journal), Some(devices), Some(sessions)) = (
        &state.host.execution_recovery,
        // The journal can outlive the HTTP router in a retired tool generation.
        // Keeping DeviceCredentials alive there would also retain service.lock.
        state.lifecycle_context().and_then(|root| {
            let service = root
                .get::<crate::device_credentials::DeviceCredentials>()
                .ok()?;
            Some(Arc::downgrade(service.trace(root.clone()).original()))
        }),
        state.session_service(),
    ) else {
        return agent_plugin_http::HostRoutes::new();
    };
    let sessions = Arc::downgrade(&sessions);
    let _ = journal.set_work_item_guard(move |sid, workspace, digest| {
        let Some(devices) = devices.upgrade() else {
            return false;
        };
        let Ok(Some(principal)) = devices.browser_read_principal(digest) else {
            return false;
        };
        if principal.owner_id != "local-user" || !principal.scopes.contains(&TokenScope::Write)
        {
            return false;
        }
        sid.is_empty()
            || sessions.upgrade().is_some_and(|s| {
                s.api
                    .get_cwd(&SessionId::from(sid))
                    .is_ok_and(|path| path.to_str() == Some(workspace))
            })
    });
    let _ = journal.set_work_item_availability(|headers| {
        headers
            .downcast_ref::<HeaderMap>()
            .and_then(|headers| request_actor(headers).ok())
            .map(|actor| actor.0)
    });
    codeagent_plugin_session_controller::shared::work_item_routes(
        agent_plugin_http::HostMethod::post(create),
        agent_plugin_http::HostMethod::get(read),
        agent_plugin_http::HostMethod::post(transfer),
    )
    .with_state(state)
}

// Plugin endpoints are matched inside the HTTP fallback, after the host's
// admission layer. Decode that single segment just as axum's Path extractor
// does. Form delimiters are escaped first so they stay part of the opaque ID.
fn plugin_session_id(path: &str) -> Option<String> {
    decode_segment(codeagent_plugin_session_controller::shared::session_segment(path)?)
}

fn decode_segment(raw: &str) -> Option<String> {
    if !raw.contains('%') {
        return Some(raw.to_owned());
    }
    let encoded = raw
        .replace('+', "%2B")
        .replace('&', "%26")
        .replace('=', "%3D");
    form_urlencoded::parse(encoded.as_bytes())
        .next()
        .map(|(id, _)| id.into_owned())
}

pub(in crate::service) async fn prepare(
    state: &ServerState,
    parts: &mut axum::http::request::Parts,
    body: &[u8],
) -> Result<Option<WorkItemTurn>, Response> {
    use axum::extract::FromRequestParts;
    let supplied = parts.headers.contains_key("x-codeagent-activation");
    let Some(journal) = state
        .host
        .execution_recovery
        .as_ref()
        .filter(|j| j.work_items_enabled())
    else {
        return if supplied {
            Err(StatusCode::CONFLICT.into_response())
        } else {
            Ok(None)
        };
    };
    let path = parts.uri.path().to_owned();
    use crate::service::host_activity::Settlement;
    let settlement = (parts.method == axum::http::Method::POST)
        .then(|| Settlement::resolve(&path))
        .flatten();
    let permission = matches!(settlement, Some((Settlement::Permission, _)));
    let target_id = || {
        settlement
            .and_then(|(_, raw)| decode_segment(raw))
            .ok_or_else(|| StatusCode::BAD_REQUEST.into_response())
    };
    let params = Path::<std::collections::HashMap<String, String>>::from_request_parts(parts, &())
        .await
        .ok()
        .map(|Path(map)| map)
        .unwrap_or_default();
    let session = if permission {
        use codeagent_plugin_permission_approval::contracts::permission_approval::ManagePermissionApproval;
        let id = target_id()?;
        let approval = state
            .permission_approval()
            .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        approval
            .get_permission_ask(id)
            .await
            .map_err(|_| StatusCode::NOT_FOUND.into_response())?
            .scope
            .session
    } else if matches!(settlement, Some((Settlement::Question, _))) {
        let id = target_id()?;
        let service = state
            .ask_user_question()
            .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        let pending = service
            .tool()
            .store()
            .pending(&id)
            .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
        Some(pending.session_id)
    } else if matches!(settlement, Some((Settlement::Task, _))) {
        let id = target_id()?;
        let jobs = state
            .task_jobs()
            .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        let job = jobs
            .registry()
            .get(&task_jobs_contracts::JobId::new(id))
            .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
        Some(job.owner.as_str().to_owned())
    } else {
        ["session_id", "sessionID", "sessionId"]
            .iter()
            .find_map(|k| params.get(*k).cloned())
            .or_else(|| plugin_session_id(&path))
    };
    let Some(session) = session else {
        return if supplied {
            Err(StatusCode::BAD_REQUEST.into_response())
        } else {
            Ok(None)
        };
    };
    if journal
        .work_item(&session)
        .map_err(|e| error(e).into_response())?
        .is_none()
    {
        return if supplied {
            Err(StatusCode::CONFLICT.into_response())
        } else {
            Ok(None)
        };
    }
    let actor = actor(state, &parts.headers).map_err(IntoResponse::into_response)?;
    let field = |key: &str| -> Result<String, Response> {
        let mut values = parts.headers.get_all(key).iter();
        let value = values
            .next()
            .and_then(|s| s.to_str().ok())
            .filter(|s| !s.is_empty() && s.len() <= 128 && values.next().is_none())
            .ok_or_else(|| StatusCode::FORBIDDEN.into_response())?;
        Ok(value.to_owned())
    };
    let activation = field("x-codeagent-activation")?;
    journal
        .resolve_work_item(&session, &activation, &actor.0)
        .map_err(|e| error(e).into_response())?;
    if settlement.is_some() {
        if permission
            && !serde_json::from_slice::<Value>(body).is_ok_and(|v| {
                matches!(
                    v.get("reply").and_then(Value::as_str),
                    Some("once" | "reject")
                )
            })
        {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        let lease = journal
            .acquire_mutation_lease(&session, &activation, &actor.0)
            .map_err(|e| error(e).into_response())?;
        parts.extensions.insert(lease);
        return Ok(None);
    }
    if parts.method != axum::http::Method::POST
        || crate::service::host_activity::route_parameter(
            codeagent_plugin_session_controller::PROMPT_ASYNC_PATH,
            &path,
        )
        .is_none()
    {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let input: Value =
        serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
    if !input.as_object().is_some_and(|v| {
        v.keys()
            .all(|k| matches!(k.as_str(), "parts" | "messageID" | "queued"))
    }) || input.get("queued") != Some(&Value::Bool(true))
    {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    let key = field("idempotency-key")?;
    let body_digest = format!("{:x}", Sha256::digest(body));
    let prior = journal
        .work_item_request(&session, &activation, &actor.0, &key)
        .map_err(|e| error(e).into_response())?;
    if let Some(prior) = prior {
        if prior["activation"].as_str() != Some(activation.as_str())
            || prior["body_digest"].as_str() != Some(body_digest.as_str())
        {
            return Err(StatusCode::CONFLICT.into_response());
        }
        return Err((
            StatusCode::ACCEPTED,
            Json(json!({"sessionID":session,"submissionID":prior["submission"],"replayed":true})),
        )
            .into_response());
    }
    Ok(Some(WorkItemTurn {
        session,
        activation,
        credential_digest: actor.0,
        request_id: key,
        body_digest,
    }))
}

#[cfg(test)]
#[path = "../../../tests/unit/service/execution_recovery/work_items.rs"]
mod tests;
