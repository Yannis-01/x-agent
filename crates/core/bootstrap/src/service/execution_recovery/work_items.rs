//! Local handoff for paired devices. The activation is scoped to one host boot and
//! device credential. Work-item execution and ordinary recovery share a transaction.
use super::{Connection, Error, Journal, OptionalExtension, params, unavailable};
use crate::{
    RequestIdentity, ServerState,
    device_credentials::{TokenScope, token_digest},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use core_contracts::SessionId;
use core_runtime_services::recovery::{WorkItemTurn, work_item_turn};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

type BindingGuard = dyn Fn(&str, &str, &str) -> bool + Send + Sync;

#[derive(Clone, Default)]
pub(super) struct WorkItems {
    enabled: Arc<AtomicBool>,
    guard: Arc<OnceLock<Arc<BindingGuard>>>,
    writes: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
}

struct Grant {
    id: String,
    session: String,
    workspace: String,
    title: String,
    revision: i64,
    activation: String,
    digest: String,
    boot: String,
}

struct Actor(String);

/// Keep the old activation current through the actual approval decision or abort.
pub(in crate::service) struct MutationLease(WorkItems, String);
impl Drop for MutationLease {
    fn drop(&mut self) {
        let mut writes = self.0.writes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = writes.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                writes.remove(&self.1);
            }
        }
    }
}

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

pub(super) fn init(db: &Connection) -> Result<WorkItems, rusqlite::Error> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS local_work_items (
        id TEXT PRIMARY KEY,session TEXT NOT NULL UNIQUE,workspace TEXT NOT NULL,title TEXT NOT NULL,
        revision INTEGER NOT NULL,activation TEXT NOT NULL UNIQUE,digest TEXT NOT NULL,boot TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS local_work_requests (
            session TEXT NOT NULL,request_key TEXT NOT NULL,activation TEXT NOT NULL,
            body_digest TEXT NOT NULL,submission TEXT NOT NULL,
            PRIMARY KEY(session,request_key),UNIQUE(session,submission));
        CREATE TABLE IF NOT EXISTS local_work_effects (
            session TEXT NOT NULL,activation TEXT NOT NULL,run TEXT NOT NULL,call TEXT NOT NULL,
            operation_digest TEXT NOT NULL,PRIMARY KEY(session,run,call));")?;
    let active: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM local_work_items)", [], |r| {
        r.get(0)
    })?;
    Ok(WorkItems {
        enabled: Arc::new(AtomicBool::new(active)),
        ..Default::default()
    })
}

fn grant(db: &Connection, sid: &str) -> Result<Option<Grant>, Error> {
    db.query_row(
        "SELECT id,session,workspace,title,revision,activation,digest,boot
         FROM local_work_items WHERE session=?",
        [sid],
        |r| {
            Ok(Grant {
                id: r.get(0)?,
                session: r.get(1)?,
                workspace: r.get(2)?,
                title: r.get(3)?,
                revision: r.get(4)?,
                activation: r.get(5)?,
                digest: r.get(6)?,
                boot: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(unavailable)
}

fn snapshot(db: &Connection, item: &Grant) -> Result<Value, Error> {
    let last = db
        .query_row(
            "SELECT i.submission,i.run,i.phase FROM inputs i
         JOIN local_work_requests r USING(session,submission)
         WHERE i.session=? ORDER BY i.seq DESC LIMIT 1",
            [&item.session],
            |r| {
                Ok(json!({
                    "submission":r.get::<_,String>(0)?,
                    "run":r.get::<_,Option<String>>(1)?,
                    "phase":r.get::<_,String>(2)?
                }))
            },
        )
        .optional()
        .map_err(unavailable)?;
    Ok(json!({
        "id":item.id, "session_id":item.session,"title":item.title,
        "revision":item.revision, "execution":last
    }))
}

impl Journal {
    fn check_actor(&self, session: &str, workspace: &str, digest: &str) -> Result<(), Error> {
        let guard = self.work_items.guard.get().ok_or(Error::Unavailable)?;
        if !guard(session, workspace, digest) {
            return Err(Error::UnsafeResume);
        }
        Ok(())
    }

    fn resolve_binding(&self, item: &Grant, activation: &str, digest: &str) -> Result<(), Error> {
        if item.activation != activation || item.digest != digest || item.boot != self.boot {
            return Err(Error::StaleAttempt);
        }
        self.check_actor(&item.session, &item.workspace, digest)
    }

    fn issued(&self, db: &Connection, sid: &str, actor: &Actor) -> Result<Value, Error> {
        let item = grant(db, sid)?.ok_or(Error::Unavailable)?;
        self.resolve_binding(&item, &item.activation, &actor.0)?;
        let mut view = snapshot(db, &item)?;
        view["activation"] = Value::String(item.activation);
        Ok(view)
    }

    // WebSocket command frames do not carry a per-operation activation.
    pub(in crate::service) fn requires_activation(&self, session: &str) -> Result<bool, Error> {
        if !self.work_items.enabled.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.transaction(|db| Ok(grant(db, session)?.is_some()))
    }

    fn register_item(
        &self,
        actor: &Actor,
        session: &str,
        workspace: &str,
        title: &str,
    ) -> Result<Value, Error> {
        self.transaction(|db| {
            self.check_actor(session, workspace, &actor.0)?;
            // Session creation publishes an ID before this transaction. A session
            // that already admitted unrelated input must never become managed.
            let count = db
                .execute(
                    "INSERT INTO local_work_items
                 SELECT hex(randomblob(16)),?1,?2,?3,1,hex(randomblob(16)),?4,?5
                 WHERE NOT EXISTS (SELECT 1 FROM inputs WHERE session=?1)",
                    params![session, workspace, title, actor.0, self.boot],
                )
                .map_err(unavailable)?;
            if count != 1 {
                return Err(Error::StaleAttempt);
            }
            self.work_items.enabled.store(true, Ordering::Release);
            self.issued(db, session, actor)
        })
    }

    fn transfer(&self, actor: &Actor, id: &str, sid: &str, revision: i64) -> Result<Value, Error> {
        self.transaction(|db| {
            let item = grant(db,sid)?.ok_or(Error::InvalidOperation)?;
            if item.id != id || item.revision != revision || revision == i64::MAX {
                return Err(Error::StaleAttempt);
            }
            self.check_actor(sid,&item.workspace,&actor.0)?;
            if self.work_items.writes.lock().map_err(|_| Error::Unavailable)?.contains_key(sid) {
                return Err(Error::StaleAttempt);
            }
            let count = db.execute(
                "UPDATE local_work_items SET revision=revision+1,activation=hex(randomblob(16)),digest=?,boot=?
                 WHERE id=? AND session=? AND revision=? AND activation=?",
                params![actor.0,self.boot,id,sid,revision,item.activation],
            ).map_err(unavailable)?;
            if count != 1 { return Err(Error::StaleAttempt); }
            self.issued(db,sid,actor)
        })
    }

    pub(super) fn check_work_item_execution(
        &self,
        db: &Connection,
        sid: &str,
        sub: &str,
    ) -> Result<(), Error> {
        if !self.work_items.enabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(item) = grant(db, sid)? else {
            return Ok(());
        };
        let activation: String = db
            .query_row(
                "SELECT activation FROM local_work_requests WHERE session=? AND submission=?",
                params![sid, sub],
                |r| r.get(0),
            )
            .optional()
            .map_err(unavailable)?
            .ok_or(Error::StaleAttempt)?;
        self.resolve_binding(&item, &activation, &item.digest)
    }

    pub(super) fn report_execution(
        &self,
        db: &Connection,
        session: &str,
        submission: &str,
        restoring: bool,
    ) -> Result<(), Error> {
        if !self.work_items.enabled.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(item) = grant(db, session)? else {
            return Ok(());
        };
        // A paired device grant can never be replayed under a launcher identity.
        if restoring {
            return Err(Error::UnsafeResume);
        }
        let turn = work_item_turn().ok_or(Error::UnsafeResume)?;
        if turn.session != session {
            return Err(Error::UnsafeResume);
        }
        self.resolve_binding(&item, &turn.activation, &turn.credential_digest)?;
        let count = db
            .execute(
                "INSERT INTO local_work_requests VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![
                    session,
                    turn.request_id,
                    turn.activation,
                    turn.body_digest,
                    submission
                ],
            )
            .map_err(unavailable)?;
        if count != 1 {
            return Err(Error::StaleAttempt);
        }
        Ok(())
    }

    pub(in crate::service) fn admit_effect(
        &self,
        sid: &str,
        run: &str,
        call: &str,
        name: &str,
        args: &Value,
    ) -> bool {
        self.transaction(|db| {
            self.check_effect_grant(db, sid, run)?;
            if !self.work_items.enabled.load(Ordering::Acquire) {
                return Ok(());
            }
            let Some(item) = grant(db,sid)? else { return Ok(()); };
            let activation: String = db.query_row(
                "SELECT r.activation FROM local_work_requests r JOIN inputs i USING(session,submission)
                 WHERE i.session=? AND i.run=? AND i.boot=? AND i.phase='running'",
                params![sid,run,self.boot], |r| r.get(0),
            ).optional().map_err(unavailable)?.ok_or(Error::StaleAttempt)?;
            self.resolve_binding(&item,&activation,&item.digest)?;
            let operation = serde_json::to_vec(&(name,args)).map_err(|_|Error::InvalidOperation)?;
            let digest = format!("{:x}",Sha256::digest(operation));
            let count = db.execute(
                "INSERT INTO local_work_effects VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![sid,activation,run,call,digest],
            ).map_err(unavailable)?;
            if count != 1 { return Err(Error::StaleAttempt); }
            Ok(())
        }).is_ok()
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
    journal.check_actor_source(&actor).map_err(error)?;
    let created = sessions
        .api
        .create_session(CreateSessionParams {
            cwd: Some(cwd),
            ..Default::default()
        })
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    journal
        .register_item(
            &actor,
            created.context.session_id.as_str(),
            &workspace,
            input.title.trim(),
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
    journal
        .transaction(|db| {
            let sid: String = db
                .query_row(
                    "SELECT session FROM local_work_items WHERE id=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(unavailable)?
                .ok_or(Error::InvalidOperation)?;
            // A restart may leave the dedicated session closed. Looking up the
            // revision neither reopens it nor reveals the previous activation.
            journal.check_actor_source(&actor)?;
            snapshot(db, &grant(db, &sid)?.ok_or(Error::InvalidOperation)?)
        })
        .map(Json)
        .map_err(error)
}

async fn transfer(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<Transfer>,
) -> Result<Json<Value>, StatusCode> {
    let actor = actor(&state, &headers)?;
    let journal = journal(&state)?;
    journal.check_actor_source(&actor).map_err(error)?;
    let sessions = state
        .session_service()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let sid = SessionId::from(input.session_id.as_str());
    if sessions.api.get_cwd(&sid).is_err() {
        journal
            .transaction(|db| {
                let item = grant(db, sid.as_str())?.ok_or(Error::InvalidOperation)?;
                if item.id != id || item.revision != input.revision {
                    return Err(Error::StaleAttempt);
                }
                Ok(())
            })
            .map_err(error)?;
        sessions
            .api
            .open_session(&sid, None, None)
            .await
            .map_err(|_| StatusCode::CONFLICT)?;
    }
    journal
        .transfer(&actor, &id, sid.as_str(), input.revision)
        .map(Json)
        .map_err(error)
}

impl Journal {
    fn check_actor_source(&self, actor: &Actor) -> Result<(), Error> {
        self.check_actor("", "", &actor.0)
    }
}

impl Journal {
    pub(in crate::service) fn work_items_available(&self, headers: &HeaderMap) -> bool {
        request_actor(headers).is_ok_and(|actor| self.check_actor("", "", &actor.0).is_ok())
    }
}

pub(in crate::service) fn routes(state: ServerState) -> Router {
    let (Some(journal), Some(devices), Some(sessions)) = (
        &state.execution_recovery,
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
        return Router::new();
    };
    let sessions = Arc::downgrade(sessions);
    let _ = journal
        .work_items
        .guard
        .set(Arc::new(move |sid, workspace, digest| {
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
        }));
    Router::new()
        .route("/api/v2/work-items", post(create))
        .route("/api/v2/work-items/{id}", get(read))
        .route("/api/v2/work-items/{id}/takeover", post(transfer))
        .layer(axum::extract::DefaultBodyLimit::max(8192))
        .with_state(state)
}

// Plugin endpoints are matched inside the HTTP fallback, after the host's
// admission layer. Decode that single segment just as axum's Path extractor
// does. Form delimiters are escaped first so they stay part of the opaque ID.
fn plugin_session_id(path: &str) -> Option<String> {
    let tail = path
        .strip_prefix("/api/v2/session/")
        .or_else(|| path.strip_prefix("/api/v1/session/"))?;
    let raw = tail.split('/').next().filter(|s| !s.is_empty())?;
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
        .execution_recovery
        .as_ref()
        .filter(|j| j.work_items.enabled.load(Ordering::Acquire))
    else {
        return if supplied {
            Err(StatusCode::CONFLICT.into_response())
        } else {
            Ok(None)
        };
    };
    let path = parts.uri.path().to_owned();
    let matched = parts
        .extensions
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str())
        .unwrap_or_default();
    let permission = crate::permission_http::REPLY_PATHS.contains(&matched);
    let question = crate::question_http::REPLY_PATHS.contains(&matched)
        || crate::question_http::REJECT_PATHS.contains(&matched);
    let task = matched == crate::task_http::CANCEL_PATH;
    let params = Path::<std::collections::HashMap<String, String>>::from_request_parts(parts, &())
        .await
        .ok()
        .map(|Path(map)| map)
        .unwrap_or_default();
    let session = if permission {
        use codeagent_plugin_permission_approval::contracts::permission_approval::ManagePermissionApproval;
        let id = params
            .get("requestID")
            .or_else(|| params.get("request_id"))
            .ok_or_else(|| StatusCode::BAD_REQUEST.into_response())?;
        let approval = state
            .permission_approval()
            .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        approval
            .get_permission_ask(id.clone())
            .await
            .map_err(|_| StatusCode::NOT_FOUND.into_response())?
            .scope
            .session
    } else if question {
        let id = params
            .get("request_id")
            .ok_or_else(|| StatusCode::BAD_REQUEST.into_response())?;
        let service = state
            .ask_user_question()
            .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        let pending = service
            .tool()
            .store()
            .pending(id)
            .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
        Some(pending.session_id)
    } else if task {
        let id = params
            .get("task_id")
            .ok_or_else(|| StatusCode::BAD_REQUEST.into_response())?;
        let jobs = state
            .task_jobs()
            .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        let job = jobs
            .registry()
            .get(&task_jobs_contracts::JobId::new(id.clone()))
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
    let item = journal
        .transaction(|db| grant(db, &session))
        .map_err(|e| error(e).into_response())?;
    let Some(item) = item else {
        return if supplied {
            Err(StatusCode::CONFLICT.into_response())
        } else {
            Ok(None)
        };
    };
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
        .resolve_binding(&item, &activation, &actor.0)
        .map_err(|e| error(e).into_response())?;
    if permission
        || question
        || task
        || (path.starts_with("/api/v2/session/") && path.ends_with("/abort"))
    {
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
            .transaction(|db| {
                let current = grant(db, &session)?.ok_or(Error::StaleAttempt)?;
                journal.resolve_binding(&current, &activation, &actor.0)?;
                *journal
                    .work_items
                    .writes
                    .lock()
                    .map_err(|_| Error::Unavailable)?
                    .entry(session.clone())
                    .or_default() += 1;
                Ok(Arc::new(MutationLease(
                    journal.work_items.clone(),
                    session.clone(),
                )))
            })
            .map_err(|e| error(e).into_response())?;
        parts.extensions.insert(lease);
        return Ok(None);
    }
    if !path.starts_with("/api/v2/session/") || !path.ends_with("/prompt_async") {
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
    let prior = journal.transaction(|db| {
        let current = grant(db,&session)?.ok_or(Error::StaleAttempt)?;
        journal.resolve_binding(&current,&activation,&actor.0)?;
        db.query_row(
            "SELECT activation,body_digest,submission FROM local_work_requests WHERE session=? AND request_key=?",
            params![session,key],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)),
        ).optional().map_err(unavailable)
    }).map_err(|e|error(e).into_response())?;
    if let Some((previous, digest, submission)) = prior {
        if previous != activation || digest != body_digest {
            return Err(StatusCode::CONFLICT.into_response());
        }
        return Err((
            StatusCode::ACCEPTED,
            Json(json!({"sessionID":session,"submissionID":submission,"replayed":true})),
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
