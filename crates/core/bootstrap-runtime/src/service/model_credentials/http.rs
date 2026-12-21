//! 原生本机管理入口。预览验证密钥，确认只交付一次性票据。

use super::{Failure, ModelCredentials, digest};
use crate::{
    ServerState,
    service::{ShutdownSignal, access::TrustedProfileOperator},
    write_json::WriteJson,
};
use agent_local_credentials::MAX_MODEL_CREDENTIAL_BYTES;
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer};
use serde_json::json;
use std::sync::Arc;
use zeroize::Zeroizing;

const PATH: &str = "/api/v1/admin/model-credential";
const ROTATE: &str = "/api/v1/admin/model-credential/rotate";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    request_id: String,
    idempotency_key: String,
    // 首次轮换必须显式声明期望版本为空。省略字段不能代表同意替换。
    #[serde(deserialize_with = "Option::deserialize")]
    expected_version: Option<String>,
    credential: Option<Secret>,
    confirmation_token: Option<String>,
}

struct Secret(Zeroizing<String>);

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|value| Self(Zeroizing::new(value)))
    }
}

pub(super) struct Command {
    pub(super) request_id: String,
    pub(super) idempotency_key: String,
    pub(super) expected_version: Option<String>,
    pub(super) actor: String,
}

impl Command {
    pub(super) fn request_key(&self) -> String {
        digest(
            b"codeagent.model-rotation.request.v1\0",
            &[&self.idempotency_key],
        )
    }

    pub(super) fn confirmation_hash(&self, token: &str) -> String {
        digest(
            b"codeagent.model-rotation.confirmation.v1\0",
            &[
                &self.request_id,
                &self.idempotency_key,
                self.expected_version.as_deref().unwrap_or(""),
                token,
            ],
        )
    }

    fn valid(&self) -> bool {
        [&self.request_id, &self.idempotency_key]
            .into_iter()
            .all(|key| {
                !key.is_empty()
                    && key.len() <= 128
                    && key.bytes().all(|byte| byte.is_ascii_graphic())
            })
            && self
                .expected_version
                .as_ref()
                .is_none_or(|value| is_hex(value, 32))
    }
}

pub(in crate::service) fn routes(state: ServerState) -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(PATH, agent_plugin_http::HostMethod::get(read))
        .route(ROTATE, agent_plugin_http::HostMethod::post(rotate))
        .layer(DefaultBodyLimit::max(4 * 1024))
        .with_state(state)
}

async fn read(
    State(state): State<ServerState>,
    operator: Option<Extension<TrustedProfileOperator>>,
    headers: HeaderMap,
) -> Response {
    let (credentials, _) = match authorize(state, operator, &headers) {
        Ok(context) => context,
        Err(status) => return error(status),
    };
    respond(
        StatusCode::OK,
        tokio::task::spawn_blocking(move || Ok(json!({"active_version": credentials.active()?})))
            .await
            .unwrap_or(Err(Failure::Unavailable)),
    )
}

async fn rotate(
    State(state): State<ServerState>,
    operator: Option<Extension<TrustedProfileOperator>>,
    shutdown: Option<Extension<ShutdownSignal>>,
    headers: HeaderMap,
    WriteJson(input): WriteJson<Input>,
) -> Response {
    let (credentials, actor) = match authorize(state, operator, &headers) {
        Ok(context) => context,
        Err(status) => return error(status),
    };
    let command = Command {
        request_id: input.request_id,
        idempotency_key: input.idempotency_key,
        expected_version: input.expected_version,
        actor,
    };
    if !command.valid() {
        return error(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if shutdown
        .as_ref()
        .is_some_and(|Extension(signal)| *signal.0.borrow())
    {
        return error(StatusCode::SERVICE_UNAVAILABLE);
    }
    match (input.credential, input.confirmation_token) {
        (Some(Secret(credential)), None) if credential.len() <= MAX_MODEL_CREDENTIAL_BYTES => {
            let current = credentials.clone();
            let expected = command.expected_version.clone();
            let valid = tokio::task::spawn_blocking(move || {
                if current.active()? == expected {
                    Ok(())
                } else {
                    Err(Failure::Conflict)
                }
            })
            .await
            .unwrap_or(Err(Failure::Unavailable));
            if let Err(failure) = valid {
                return respond(StatusCode::ACCEPTED, Err(failure));
            }
            let probe = match credentials.probe(&credential).await {
                Ok(probe) => probe,
                Err(failure) => return respond(StatusCode::ACCEPTED, Err(failure)),
            };
            respond(
                StatusCode::ACCEPTED,
                tokio::task::spawn_blocking(move || {
                    if shutdown.is_some_and(|Extension(signal)| *signal.0.borrow()) {
                        return Err(Failure::Unavailable);
                    }
                    let confirmation = credentials.prepare(&command, credential, probe)?;
                    Ok(json!({"state":"confirmation_required","confirmation_token":confirmation}))
                })
                .await
                .unwrap_or(Err(Failure::Unavailable)),
            )
        }
        (None, Some(confirmation)) if is_hex(&confirmation, 64) => respond(
            StatusCode::ACCEPTED,
            tokio::task::spawn_blocking(move || {
                if shutdown.is_some_and(|Extension(signal)| *signal.0.borrow()) {
                    return Err(Failure::Unavailable);
                }
                let version = credentials.confirm(&command, &confirmation)?;
                Ok(json!({"state":"applied","version":version}))
            })
            .await
            .unwrap_or(Err(Failure::Unavailable)),
        ),
        _ => error(StatusCode::UNPROCESSABLE_ENTITY),
    }
}

fn authorize(
    state: ServerState,
    operator: Option<Extension<TrustedProfileOperator>>,
    headers: &HeaderMap,
) -> Result<(Arc<ModelCredentials>, String), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }
    let actor = match operator.map(|Extension(auth)| auth) {
        Some(TrustedProfileOperator::Launcher) => "launcher:local-user".to_owned(),
        Some(TrustedProfileOperator::Managed(device)) => format!("profile-operator:{device}"),
        None => return Err(StatusCode::FORBIDDEN),
    };
    Ok((
        state
            .model_credentials
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
        actor,
    ))
}

fn respond(status: StatusCode, result: Result<serde_json::Value, Failure>) -> Response {
    match result {
        Ok(body) => (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response(),
        Err(failure) => error(match failure {
            Failure::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
            Failure::Conflict => StatusCode::CONFLICT,
            Failure::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }),
    }
}

fn error(status: StatusCode) -> Response {
    let (code, detail) = match status {
        StatusCode::FORBIDDEN => (
            "permission_denied",
            "model credential management requires a trusted local operator",
        ),
        StatusCode::CONFLICT => (
            "conflict",
            "model credential version or confirmation did not match",
        ),
        StatusCode::UNPROCESSABLE_ENTITY => (
            "validation",
            "model credential command or candidate was rejected",
        ),
        _ => ("unavailable", "model credential management is unavailable"),
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        agent_plugin_http::ApiError::from_status(status, code, detail)
            .with_retryable(status.is_server_error()),
    )
        .into_response()
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'))
}
