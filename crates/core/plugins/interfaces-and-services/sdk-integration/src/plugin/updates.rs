//! SDK 接入层对产品更新 Facade 的 HTTP 投影。

use agent_plugin_http::{Json, Query};
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service, ServiceLookupError};
use core_runtime_services::edge::UpdateRoutesService;
use core_wire::ErrorResponse;
use futures_util::{Stream, StreamExt, stream::BoxStream};
use serde::de::DeserializeOwned;
use std::{convert::Infallible, future::ready, io, sync::Arc};
use tokio::sync::watch;
use updates_and_operations_contracts::{
    service::{UpdateFacade, UpdateFacadeService},
    updates as domain, wire,
};

pub struct UpdateRoutesPlugin;

impl Plugin for UpdateRoutesPlugin {
    type Config = watch::Sender<bool>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        UpdateRoutesService::NAME
    }

    fn prepare(&self, shutdown: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(shutdown)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<UpdateFacadeService>()
    }

    async fn apply(&self, ctx: PluginRunContext, shutdown: &Self::Input) -> io::Result<()> {
        let facade = match ctx.service_snapshot::<UpdateFacadeService>() {
            Ok(facade) => Some(facade),
            Err(ServiceLookupError::Missing { .. }) => None,
            Err(error) => return Err(io::Error::other(error)),
        };
        let router = routes(RoutesState {
            facade,
            shutdown: shutdown.clone(),
        });
        ctx.provide(Arc::new(UpdateRoutesService(router)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[derive(Clone)]
struct RoutesState {
    facade: Option<Arc<UpdateFacadeService>>,
    shutdown: watch::Sender<bool>,
}

fn routes(state: RoutesState) -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(wire::CHECK_PATH, agent_plugin_http::HostMethod::get(check))
        .route(
            wire::DOWNLOAD_PATH,
            agent_plugin_http::HostMethod::post(download).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            wire::INSTALL_PATH,
            agent_plugin_http::HostMethod::post(install).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            wire::PREPARE_PATH,
            agent_plugin_http::HostMethod::post(prepare).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            wire::CHECK_VERSION_ACCESS_PATH,
            agent_plugin_http::HostMethod::get(access),
        )
        .with_state(state)
}

async fn check(
    State(state): State<RoutesState>,
    Query(query): Query<wire::UpdateCheckQuery>,
) -> Response {
    let Some(facade) = state.facade else {
        return update_error(domain::UpdateError::Unconfigured);
    };
    let checked = if query.force_only {
        facade.check_forced_update().await
    } else {
        facade.check_update().await
    };
    let result = match checked {
        Ok(result) => result,
        Err(error) => return update_error(error),
    };
    let update = result.offer.as_ref().map(|offer| wire::UpdateInfo {
        version: offer.package.version.clone(),
        download_url: offer.package.download_url.clone(),
        sha256: offer.package.sha256.clone(),
        force: Some(offer.kind == domain::UpdateKind::Forced),
        gray_group: offer.package.gray_group.clone(),
        release_notes: offer.package.release_notes.clone(),
    });
    let response = wire::UpdateCheck {
        update,
        current_version: result.current_version,
        offer: result.offer.map(|offer| wire::UpdateOffer {
            kind: match offer.kind {
                domain::UpdateKind::Available => wire::UpdateKind::Available,
                domain::UpdateKind::Forced => wire::UpdateKind::Forced,
            },
            package: wire_package(offer.package),
        }),
        offer_id: result.offer_id,
        disabled_at: result.disabled_at,
        staged_version: result.staged_version,
        staged_commit_id: result.staged_commit_id,
        staged_sha256: result.staged_sha256,
        force_update_cleared: result.force_update_cleared,
        background_preparation: result.background_preparation,
        silent_update_failed: result.silent_update_failed,
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
}

async fn access(State(state): State<RoutesState>) -> Response {
    let access = if let Some(facade) = state.facade {
        match facade.check_version_access().await {
            Ok(access) => access,
            Err(error) => return update_error(error),
        }
    } else {
        domain::AccessResult::open()
    };
    let response = wire::VersionAccessResponse {
        code: 200,
        data: wire::VersionAccess {
            allowed: access.accessible,
            current_version: access.current_version,
            rollback_package: access.rollback_package.map(wire_package),
            latest_packages: access
                .latest_packages
                .map(|packages| packages.into_iter().map(wire_package).collect()),
        },
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(response)).into_response()
}

fn wire_package(package: domain::ReleasePackage) -> wire::ReleasePackage {
    wire::ReleasePackage {
        package_version: package.version,
        package_type: package.package_type,
        download_url: package.download_url,
        signature_url: package.signature_url,
        package_name: package.package_name,
        tag: package.tag,
        create_time: package.create_time,
        commit_id: package.commit_id,
        build_time: package.build_time,
        sha256: package.sha256,
    }
}

async fn download(State(state): State<RoutesState>, request: Request) -> Response {
    let request: wire::DownloadRequest = match read_json(request, &state).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let events = state.facade.map_or_else(unconfigured_stream, |facade| {
        facade.download_update(domain::DownloadInput {
            url: request.url,
            sha256: request.sha256,
            dest_path: request.dest_path,
        })
    });
    sse(events, |result| {
        let (message, path, error_code) = match result {
            Ok(receipt) => ("Download complete", receipt.local_path, None),
            Err(error) => (error.message(), String::new(), Some(error.code())),
        };
        wire::UpdateFrame::Complete {
            success: error_code.is_none(),
            message: message.into(),
            error_code: error_code.map(str::to_owned),
            local_path: Some(path),
            should_exit: None,
            receipt: None,
        }
    })
}

async fn prepare(State(state): State<RoutesState>, request: Request) -> Response {
    let request = match read_apply_request(request, &state).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let applying = request.is_some();
    let events = state
        .facade
        .map_or_else(unconfigured_stream, |facade| match request {
            Some(request) => facade.apply_update(domain::ApplyInput {
                offer_id: request.offer_id,
            }),
            None => facade.prepare_update(),
        });
    sse(events, move |result| {
        let (message, should_exit, error_code, receipt) = match result {
            Ok(receipt) => {
                let message = install_message(&receipt);
                let should_exit = receipt.should_exit;
                if applying && should_exit {
                    state.shutdown.send_replace(true);
                }
                (
                    message,
                    should_exit,
                    None,
                    applying.then(|| wire_install_receipt(receipt)),
                )
            }
            Err(error) => (error.message(), false, Some(error.code()), None),
        };
        wire::UpdateFrame::Complete {
            success: error_code.is_none(),
            message: message.into(),
            error_code: error_code.map(str::to_owned),
            local_path: None,
            should_exit: Some(should_exit),
            receipt,
        }
    })
}

async fn install(State(state): State<RoutesState>, request: Request) -> Response {
    let request: wire::InstallRequest = match read_json(request, &state).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let Some(facade) = state.facade else {
        return update_error(domain::UpdateError::Unconfigured);
    };
    let input = domain::InstallInput {
        local_path: request.local_path,
    };
    let receipt = match facade.install_update(input).await {
        Ok(receipt) => receipt,
        Err(error) => return update_error(error),
    };
    if receipt.should_exit {
        state.shutdown.send_replace(true);
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(wire_install_receipt(receipt)),
    )
        .into_response()
}

fn wire_install_receipt(receipt: domain::InstallResult) -> wire::InstallResult {
    wire::InstallResult {
        success: true,
        message: install_message(&receipt).into(),
        staged: !receipt.activated,
        should_exit: receipt.should_exit,
        installed_version: receipt.installed_version,
        previous_version: receipt.previous_version,
        activated: receipt.activated,
    }
}

fn install_message(receipt: &domain::InstallResult) -> &'static str {
    match (receipt.activated, receipt.should_exit) {
        (true, _) => "The selected build is already active",
        (false, true) => "Update prepared, restarting to apply",
        (false, false) => "Update prepared, restart to apply",
    }
}

fn unconfigured_stream<T: Send + 'static>() -> BoxStream<'static, domain::TransferEvent<T>> {
    futures_util::stream::once(ready(domain::TransferEvent::Complete(Err(
        domain::UpdateError::Unconfigured,
    ))))
    .boxed()
}

fn sse<T>(
    events: impl Stream<Item = domain::TransferEvent<T>> + Send + 'static,
    complete: impl Fn(Result<T, domain::UpdateError>) -> wire::UpdateFrame + Send + 'static,
) -> Response {
    let stream = events.map(move |event| {
        let (name, frame) = match event {
            domain::TransferEvent::Progress { downloaded, total } => (
                "progress",
                wire::UpdateFrame::Progress {
                    downloaded,
                    total: total.unwrap_or_default(),
                    percent: total
                        .filter(|total| *total != 0)
                        .map_or(0.0, |total| 100.0 * downloaded as f64 / total as f64),
                },
            ),
            domain::TransferEvent::Complete(result) => ("complete", complete(result)),
        };
        let event = Event::default()
            .event(name)
            .json_data(frame)
            .expect("update frames contain only JSON-serializable values");
        Ok::<_, Infallible>(event)
    });
    (
        [(header::CACHE_CONTROL, "no-store")],
        Sse::new(stream).keep_alive(KeepAlive::default()),
    )
        .into_response()
}

async fn read_json<T: DeserializeOwned>(
    request: Request,
    state: &RoutesState,
) -> Result<T, Response> {
    let mut shutdown = state.shutdown.subscribe();
    let result = tokio::select! {
        biased;
        _ = shutdown.wait_for(|stopped| *stopped) => return Err(request_error(StatusCode::SERVICE_UNAVAILABLE)),
        result = Json::<T>::from_request(request, &()) => result,
    };
    result
        .map(|Json(input)| input)
        .map_err(|response| ([(header::CACHE_CONTROL, "no-store")], response).into_response())
}

async fn read_apply_request(
    request: Request,
    state: &RoutesState,
) -> Result<Option<wire::ApplyRequest>, Response> {
    let headers = request.headers().clone();
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .cloned();
    let mut shutdown = state.shutdown.subscribe();
    let bytes = tokio::select! {
        biased;
        _ = shutdown.wait_for(|stopped| *stopped) => return Err(request_error(StatusCode::SERVICE_UNAVAILABLE)),
        result = Bytes::from_request(request, &()) => result.map_err(|error| request_error(error.status()))?,
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let mut request = Request::new(Body::from(bytes));
    *request.headers_mut() = headers;
    if let Some(route) = route {
        request.extensions_mut().insert(route);
    }
    let body: wire::ApplyRequest = read_json(request, state).await?;
    if body.offer_id.len() != 64
        || !body
            .offer_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(request_error(StatusCode::BAD_REQUEST));
    }
    Ok(Some(body))
}

fn request_error(status: StatusCode) -> Response {
    let (code, message, retryable) = if status == StatusCode::SERVICE_UNAVAILABLE {
        ("unavailable", "local service is shutting down", true)
    } else {
        ("validation", "invalid JSON request body", false)
    };
    problem(status, code, message, retryable)
}

fn update_error(error: domain::UpdateError) -> Response {
    use domain::UpdateError::*;
    let (status, retryable) = match error {
        InvalidRequest => (StatusCode::BAD_REQUEST, false),
        NoOffer | UnsupportedPackage | VerifyFailed => (StatusCode::UNPROCESSABLE_ENTITY, false),
        StateConflict => (StatusCode::CONFLICT, true),
        OfferChanged => (StatusCode::CONFLICT, false),
        AccessDenied => (StatusCode::FORBIDDEN, false),
        Timeout => (StatusCode::GATEWAY_TIMEOUT, true),
        Network | Unavailable | DownloadFailed => (StatusCode::BAD_GATEWAY, true),
        Unconfigured | Retired => (StatusCode::SERVICE_UNAVAILABLE, true),
        StageFailed => (StatusCode::INTERNAL_SERVER_ERROR, true),
    };
    problem(status, error.code(), error.message(), retryable)
}

fn problem(status: StatusCode, code: &str, message: &str, retryable: bool) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, message, retryable).with_status(status)),
    )
        .into_response()
}
