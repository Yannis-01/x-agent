//! HTTP 和会话 WebSocket 共用同一 Turn 接纳协调器及中立存储命令。

use crate::{
    ErrorResponse, RequestIdentity, ServerState, SubmitTurnRequest, TurnResponse,
    app_error_response, validation_response, write_json::WriteJson,
};
use agent_runtime_contracts::{
    AdmissionModel, AdmissionPromotion, AdmissionProvider, AdmissionVersion, TurnAdmissionError,
    TurnAdmissionPlan, TurnAdmissionReceipt, TurnAdmissionRequest, TurnAdmissionScope,
    TurnAdmissionWrite,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use codeagent_plugin_agent_runtime::v1::application::{AppError, TurnSnapshot, TurnTransition};
use core_contracts::{
    IdempotencyKey, KernelModelProvider, ModelRef, ModelRouteScope, RequestId, SessionId,
    SubmitTurn,
};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};

mod backend;
pub(crate) use backend::{TurnAdmissionPlugin, TurnAdmissionService};

pub(crate) async fn submit_turn(
    State(state): State<ServerState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    WriteJson(input): WriteJson<SubmitTurnRequest>,
) -> Response {
    let Some(identity) = state.identify(&headers, crate::device_credentials::TokenScope::Write)
    else {
        return problem(
            StatusCode::UNAUTHORIZED,
            "permission_denied",
            "Bearer token required",
            false,
            None,
        );
    };
    execute_submit(&state, &identity, session_id, input)
}

pub(crate) fn execute_submit(
    state: &ServerState,
    identity: &RequestIdentity,
    session_id: String,
    input: SubmitTurnRequest,
) -> Response {
    let request_id = input.request_id.clone();
    let backend = state.turn_admission();
    if let Some(backend) = backend
        && let Err(error) = backend.check_admission_health()
    {
        return store_problem(error, &request_id);
    }
    let default_branch = format!("branch-{session_id}");
    let branch_id = input.branch_id.as_deref().unwrap_or(&default_branch);
    if input.branch_id.is_some() && !crate::session_branches::valid_branch_id(branch_id) {
        return validation_response("invalid branch_id", Some(&request_id));
    }
    let scope = identity.admission_scope();
    if backend.is_none() {
        if matches!(scope, TurnAdmissionScope::Owner(_)) {
            return store_problem(TurnAdmissionError::SessionNotFound, &request_id);
        }
        if branch_id != default_branch {
            return store_problem(TurnAdmissionError::BranchNotFound, &request_id);
        }
    }
    let mut submission = SubmitTurn::new(
        RequestId::from(input.request_id),
        IdempotencyKey::from(input.idempotency_key),
        SessionId::from(session_id),
        input.input,
    );
    submission.client_capabilities = input.client_capabilities;
    submission.model = input.model.map(|model| ModelRef {
        provider_id: model.provider_id,
        model_id: model.model_id,
    });
    if submission.validate().is_err() {
        return validation_response("invalid Turn submission", Some(&request_id));
    }
    let Ok(mut app) = state.lock_app() else {
        return store_problem(TurnAdmissionError::Unavailable(None), &request_id);
    };
    if let Some(backend) = backend {
        match backend.inspect_admission(TurnAdmissionRequest {
            scope,
            branch_id,
            submission: &submission,
        }) {
            Ok(Some(receipt)) => return accepted(receipt.turn_id, receipt.version),
            Ok(None) => {}
            Err(error) => return store_problem(error, &request_id),
        }
    }
    let model = match resolve_model(state, scope, &submission) {
        Ok(model) => model,
        Err(TurnAdmissionError::Conflict) if submission.model.is_some() => {
            return validation_response("requested model is not available", Some(&request_id));
        }
        Err(error) => return store_problem(error, &request_id),
    };
    match app.submit_turn_planned_with(submission, |turn, submission, promotion| {
        if backend.is_none() {
            return Ok(());
        }
        commit(
            state,
            turn,
            TurnAdmissionRequest {
                scope,
                branch_id,
                submission,
            },
            promotion,
            model.as_ref(),
        )
    }) {
        Ok(snapshot) => accepted(snapshot.turn_id.to_string(), version(&snapshot)),
        Err(AdmissionError::Replayed(receipt)) => accepted(receipt.turn_id, receipt.version),
        Err(
            AdmissionError::Application(AppError::QueueFull)
            | AdmissionError::Store(TurnAdmissionError::QueueFull),
        ) => {
            let capacity = backend.map_or(app.queue_limit(), |backend| {
                backend.queue_capacity().min(app.queue_limit())
            });
            let mut error = ErrorResponse::new("queue_full", "session queue is full", true)
                .with_request_id(request_id);
            error
                .details
                .insert("queue_capacity".to_owned(), capacity.to_string());
            (StatusCode::TOO_MANY_REQUESTS, Json(error)).into_response()
        }
        Err(AdmissionError::Application(error)) => app_error_response(error, Some(request_id)),
        Err(AdmissionError::Store(error)) => store_problem(error, &request_id),
    }
}

enum AdmissionError {
    Application(AppError),
    Store(TurnAdmissionError),
    Replayed(TurnAdmissionReceipt),
}

impl From<AppError> for AdmissionError {
    fn from(error: AppError) -> Self {
        Self::Application(error)
    }
}

struct ResolvedAdmission {
    selected: core_contracts::ModelRef,
    model_name: Option<String>,
    expected: Option<core_contracts::ModelRef>,
    expected_revision: Option<i64>,
    identity: core_contracts::TextProviderIdentity,
    scope: Option<ModelRouteScope>,
}

fn resolve_model(
    state: &ServerState,
    scope: TurnAdmissionScope<'_>,
    submission: &SubmitTurn,
) -> Result<Option<ResolvedAdmission>, TurnAdmissionError> {
    let Some(catalog) = state.model_catalog() else {
        if submission.model.is_some() {
            return Err(TurnAdmissionError::Conflict);
        }
        return Ok(None);
    };
    let session_id = submission.session_id.as_str();
    let route_scope = crate::model_scope::load_session_model_scope(state, session_id, scope)
        .map_err(admission_model_error)?;
    let (selected, expected, expected_revision) = if let Some(selected) = &submission.model {
        (selected.clone(), None, None)
    } else {
        let selector = state
            .model_selector()
            .ok_or(TurnAdmissionError::Unavailable(None))?;
        let choice = selector
            .current(session_id, scope)
            .map_err(admission_model_error)?;
        (choice.model, choice.stored, choice.revision)
    };
    let identity = match &route_scope {
        Some(scope) => catalog.resolve_for(scope, &selected),
        None => catalog.resolve(&selected),
    }
    .and_then(|provider| provider.approval_provider_identity())
    .ok_or(TurnAdmissionError::Conflict)?;
    let model_name = state
        .model_provider_management
        .as_ref()
        .map(|management| management.model_display_name_for(route_scope.as_ref(), &selected))
        .transpose()
        .map_err(|error| TurnAdmissionError::Unavailable(Some(Box::new(error))))?
        .flatten();
    Ok(Some(ResolvedAdmission {
        selected,
        model_name,
        expected,
        expected_revision,
        identity,
        scope: route_scope,
    }))
}

fn admission_model_error(error: ModelSelectionError) -> TurnAdmissionError {
    match error {
        ModelSelectionError::SessionNotFound => TurnAdmissionError::SessionNotFound,
        ModelSelectionError::ModelUnavailable => TurnAdmissionError::Conflict,
        other => TurnAdmissionError::Unavailable(Some(Box::new(other))),
    }
}

fn commit(
    state: &ServerState,
    turn: &TurnSnapshot,
    request: TurnAdmissionRequest<'_>,
    promotion: Option<&TurnTransition>,
    model: Option<&ResolvedAdmission>,
) -> Result<(), AdmissionError> {
    // 只取得已发布路由的精确身份，并将其与 Turn 和队首迁移一起持久化。
    let identity = match model {
        Some(model) => Some(model.identity.clone()),
        None => state
            .admission_provider
            .as_ref()
            .and_then(|select| select()),
    };
    let provider = identity.as_ref().map(|identity| AdmissionProvider {
        plugin_id: identity.plugin_id.as_ref(),
        plugin_version: identity.plugin_version.as_ref(),
        config_digest: identity.config_digest,
    });
    let plan = TurnAdmissionPlan {
        request,
        turn_id: turn.turn_id.as_str(),
        version: version(turn),
        promotion: promotion.map(|transition| AdmissionPromotion {
            turn_id: transition.before.turn_id.as_str(),
            session_id: transition.before.session_id.as_str(),
            before: version(&transition.before),
            after: version(&transition.after),
        }),
        model_credential_scope: state
            .model_credentials
            .as_ref()
            .map(|credentials| credentials.scope()),
        provider,
        model: model.map(|model| AdmissionModel {
            selected: &model.selected,
            expected: model.expected.as_ref(),
            expected_revision: model.expected_revision,
        }),
    };
    let write = match model {
        Some(model) => state
            .model_catalog()
            .and_then(|catalog| {
                catalog.with_pinned_model(
                    model.scope.as_ref(),
                    &model.selected,
                    &model.identity,
                    || state.commit_turn_admission(plan, model.model_name.as_deref()),
                )
            })
            .ok_or(AdmissionError::Store(TurnAdmissionError::Conflict))?,
        None => state.commit_turn_admission(plan, None),
    }
    .map_err(AdmissionError::Store)?;
    match write {
        TurnAdmissionWrite::Committed { snapshot_error, .. } => {
            if let Some(error) = snapshot_error {
                tracing::warn!(%error, "threshold snapshot capture failed after durable Turn admission");
            }
            Ok(())
        }
        // 不将本次新生成的内存计划应用到原请求已经持久化的队列。
        TurnAdmissionWrite::Replayed(receipt) => Err(AdmissionError::Replayed(receipt)),
    }
}

fn version(turn: &TurnSnapshot) -> AdmissionVersion {
    AdmissionVersion {
        state: turn.state,
        version: turn.state_version,
    }
}

fn accepted(turn_id: String, version: AdmissionVersion) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(TurnResponse {
            turn_id,
            state: format!("{:?}", version.state),
            state_version: version.version,
        }),
    )
        .into_response()
}

fn store_problem(error: TurnAdmissionError, request_id: &str) -> Response {
    let (status, code, message, retryable) = match error {
        TurnAdmissionError::SessionNotFound => {
            return app_error_response(AppError::UnknownSession, Some(request_id.to_owned()));
        }
        TurnAdmissionError::IdempotencyConflict => {
            return app_error_response(AppError::IdempotencyConflict, Some(request_id.to_owned()));
        }
        TurnAdmissionError::BranchNotFound => (
            StatusCode::NOT_FOUND,
            "not_found",
            "branch not found",
            false,
        ),
        TurnAdmissionError::Conflict => (
            StatusCode::CONFLICT,
            "conflict",
            "persisted Turn or its execution slot changed",
            true,
        ),
        TurnAdmissionError::Busy => (
            StatusCode::CONFLICT,
            "conflict",
            "turn write is temporarily busy",
            true,
        ),
        TurnAdmissionError::RecoveryRequired => (
            StatusCode::CONFLICT,
            "session_recovery_required",
            "Session requires operator recovery",
            false,
        ),
        TurnAdmissionError::MaintenanceRequired => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "primary storage requires maintenance",
            false,
        ),
        TurnAdmissionError::QueueFull => (
            StatusCode::TOO_MANY_REQUESTS,
            "queue_full",
            "session queue is full",
            true,
        ),
        TurnAdmissionError::Unavailable(source) => {
            if let Some(source) = source {
                tracing::warn!(error = %source, "Turn admission backend unavailable");
            }
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "turn persistence is unavailable",
                true,
            )
        }
    };
    problem(status, code, message, retryable, Some(request_id))
}

fn problem(
    status: StatusCode,
    code: &str,
    message: &str,
    retryable: bool,
    request_id: Option<&str>,
) -> Response {
    let mut response = ErrorResponse::new(code, message, retryable).with_status(status);
    if let Some(request_id) = request_id {
        response = response.with_request_id(request_id.to_owned());
    }
    (status, Json(response)).into_response()
}
