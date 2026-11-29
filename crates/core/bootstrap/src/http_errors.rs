use axum::{
    Json,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use serde::Serialize;
use std::panic::AssertUnwindSafe;

#[derive(Serialize)]
struct Envelope {
    error: ApiError,
}

#[derive(Serialize)]
struct ApiError {
    code: &'static str,
    error_code: &'static str,
    message: &'static str,
}

fn response(
    status: StatusCode,
    code: &'static str,
    error_code: &'static str,
    message: &'static str,
) -> Response {
    let mut response = (
        status,
        Json(Envelope {
            error: ApiError {
                code,
                error_code,
                message,
            },
        }),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json; charset=utf-8"),
    );
    response
}

pub(crate) fn route_not_found() -> Response {
    response(
        StatusCode::NOT_FOUND,
        "not_found",
        "server.route_not_found",
        "Route not found",
    )
}

pub(crate) async fn method_not_allowed() -> Response {
    response(
        StatusCode::METHOD_NOT_ALLOWED,
        "invalid_request",
        "server.invalid_request",
        "Method Not Allowed",
    )
}

pub(crate) async fn catch_panic(request: Request, next: Next) -> Response {
    match AssertUnwindSafe(next.run(request)).catch_unwind().await {
        Ok(response) => response,
        Err(_) => response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "server.error",
            "Unexpected server error",
        ),
    }
}
