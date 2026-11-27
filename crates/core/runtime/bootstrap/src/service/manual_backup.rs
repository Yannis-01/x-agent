//! 全量手动备份的授权、确认和回执。

use super::{
    ShutdownSignal,
    access::LocalAccess,
    backup_catalog::MANUAL_PREFIX,
    backup_scheduler::BackupScheduler,
    operator_maintenance::{Control, MaintenanceWrite},
};
use crate::{
    ErrorResponse, RequestIdentity, ServerState, device_credentials::TokenScope,
    write_json::WriteJson,
};
use axum::{
    Extension, Json,
    extract::{FromRequest, Request as HttpRequest, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::File,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const CONFIRMATION_TTL: Duration = Duration::from_secs(60);
const MAX_PENDING: usize = 32;
pub(super) const PATH: &str = "/api/v1/backups";

#[derive(Clone)]
pub(super) struct ManualBackup {
    scheduler: Option<BackupScheduler>,
    pending: Arc<Mutex<HashMap<String, Confirmation>>>,
    // HTTP 连接提前关闭时，已提交给阻塞线程的备份仍持有实例锁直到退出。
    instance_lock: Arc<File>,
}

impl ManualBackup {
    pub(super) fn new(scheduler: Option<BackupScheduler>, instance_lock: Arc<File>) -> Self {
        Self {
            scheduler,
            pending: Arc::new(Mutex::new(HashMap::new())),
            instance_lock,
        }
    }
}

struct Confirmation {
    request_id: String,
    maintenance: Option<MaintenanceWrite>,
    digest: [u8; 32],
    secret: String,
    expires_at: Instant,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    request_id: String,
    idempotency_key: String,
    confirmation_token: Option<String>,
}

pub(super) enum ManualError {
    Io(io::Error),
    Busy,
    Conflict,
    Confirmation,
}

impl From<io::Error> for ManualError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl ManualError {
    pub(super) fn from_storage(
        error: codeagent_plugin_session_management::storage::StorageError,
    ) -> Self {
        match error {
            codeagent_plugin_session_management::storage::StorageError::Conflict(_) => {
                Self::Conflict
            }
            error => Self::Io(io::Error::other(error)),
        }
    }
}

pub(super) async fn create(
    State(state): State<ServerState>,
    Extension(manual): Extension<ManualBackup>,
    Extension(shutdown): Extension<ShutdownSignal>,
    source: Option<Extension<MaintenanceWrite>>,
    operator: Option<Extension<Control>>,
    Extension(access): Extension<LocalAccess>,
    request: HttpRequest,
) -> Response {
    let headers = request.headers().clone();
    let WriteJson(input) = match WriteJson::<Request>::from_request(request, &state).await {
        Ok(input) => input,
        Err(error) => return error.into_response(),
    };
    match state.identify(&headers, TokenScope::Write) {
        Some(RequestIdentity::Launcher) => {}
        Some(RequestIdentity::Device { .. }) => {
            return problem(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "a trusted launcher is required for a full backup",
                false,
            );
        }
        None => {
            return problem(
                StatusCode::UNAUTHORIZED,
                "permission_denied",
                "Bearer token required",
                false,
            );
        }
    }
    if !valid_key(&input.request_id) || !valid_key(&input.idempotency_key) {
        return problem(
            StatusCode::BAD_REQUEST,
            "validation",
            "invalid backup request identity",
            false,
        );
    }
    let Some(scheduler) = manual.scheduler.clone() else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "backup service is unavailable",
            true,
        );
    };
    let maintenance = source.map(|Extension(marker)| marker);
    let privilege = if let Some(marker) = maintenance {
        let Some(Extension(operator)) = operator else {
            return error_response(ManualError::Busy);
        };
        let Some(guard) = operator.guard_write(marker).await else {
            return error_response(ManualError::Busy);
        };
        let Some(permit) = access.admit_emergency_write() else {
            return error_response(ManualError::Busy);
        };
        Some((guard, permit))
    } else {
        None
    };
    let id = format!(
        "{MANUAL_PREFIX}{:x}",
        Sha256::digest(input.idempotency_key.as_bytes())
    );
    let Some(secret) = input.confirmation_token else {
        return match manual.challenge(&id, &input.request_id, maintenance) {
            Ok((token, remaining)) => accepted(json!({
                "state": "confirmation_required",
                "confirmation_token": token,
                "expires_in_seconds": remaining
            })),
            Err(error) => error_response(error),
        };
    };
    if secret.len() != 64 || !secret.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return error_response(ManualError::Confirmation);
    }
    let digest = <[u8; 32]>::from(Sha256::digest(secret.as_bytes()));
    let instance_lock = Arc::clone(&manual.instance_lock);
    let result = tokio::task::spawn_blocking(move || {
        let (_instance_lock, _privilege) = (instance_lock, privilege);
        let confirmed = || {
            manual.pending.lock().is_ok_and(|pending| {
                pending.get(&id).is_some_and(|candidate| {
                    Instant::now() < candidate.expires_at
                        && candidate.request_id == input.request_id
                        && candidate.maintenance == maintenance
                        && bool::from(candidate.digest.ct_eq(&digest))
                })
            })
        };
        let manifest = scheduler.manual_backup(
            &id,
            &input.request_id,
            &hex::encode(digest),
            confirmed,
            shutdown.0,
        )?;
        if let Ok(mut pending) = manual.pending.lock() {
            pending.remove(&id);
        }
        Ok(json!({
            "state": "completed", "backup_id": id,
            "completed_at_unix_seconds": manifest.completed_at_unix_seconds,
            "file_size_bytes": manifest.file_size_bytes, "sha256": manifest.sha256,
        }))
    })
    .await;
    match result {
        Ok(Ok(report)) => accepted(report),
        Ok(Err(error)) => error_response(error),
        Err(error) => error_response(io::Error::other(error).into()),
    }
}

impl ManualBackup {
    fn challenge(
        &self,
        id: &str,
        request_id: &str,
        maintenance: Option<MaintenanceWrite>,
    ) -> Result<(String, u64), ManualError> {
        let mut pending = self.pending.lock().map_err(|_| ManualError::Busy)?;
        let now = Instant::now();
        pending.retain(|_, candidate| now < candidate.expires_at);
        if let Some(candidate) = pending.get(id) {
            return if candidate.request_id == request_id && candidate.maintenance == maintenance {
                let remaining = candidate.expires_at.duration_since(now);
                let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
                Ok((candidate.secret.clone(), seconds))
            } else {
                Err(ManualError::Conflict)
            };
        } else if pending.len() >= MAX_PENDING {
            return Err(ManualError::Busy);
        }
        let mut token = [0; 32];
        getrandom::fill(&mut token).map_err(io::Error::other)?;
        let secret = hex::encode(token);
        pending.insert(
            id.to_owned(),
            Confirmation {
                request_id: request_id.to_owned(),
                maintenance,
                digest: Sha256::digest(secret.as_bytes()).into(),
                secret: secret.clone(),
                expires_at: now + CONFIRMATION_TTL,
            },
        );
        Ok((secret, CONFIRMATION_TTL.as_secs()))
    }
}

fn valid_key(key: &str) -> bool {
    !key.trim().is_empty() && key.len() <= 128 && !key.chars().any(char::is_control)
}

fn accepted(body: serde_json::Value) -> Response {
    (
        StatusCode::ACCEPTED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(body),
    )
        .into_response()
}

fn error_response(error: ManualError) -> Response {
    match error {
        ManualError::Busy => problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "backup service is busy",
            true,
        ),
        ManualError::Conflict | ManualError::Confirmation => problem(
            StatusCode::CONFLICT,
            "conflict",
            "backup confirmation is invalid or conflicts",
            false,
        ),
        ManualError::Io(error) => {
            tracing::warn!(kind = ?error.kind(), "manual backup could not be completed");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "backup could not be completed",
                true,
            )
        }
    }
}

fn problem(status: StatusCode, code: &str, detail: &str, retryable: bool) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, retryable).with_status(status)),
    )
        .into_response()
}
