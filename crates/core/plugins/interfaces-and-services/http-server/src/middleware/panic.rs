use agent_plugin_http::ApiError;
use axum::{
    extract::Request,
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;

#[derive(Clone, Copy)]
pub(super) struct CaughtPanic;

pub(crate) async fn catch_panic(request: Request, next: Next) -> Response {
    match AssertUnwindSafe(next.run(request)).catch_unwind().await {
        Ok(response) => response,
        Err(_) => {
            let mut response = ApiError::internal("Unexpected server error").into_response();
            response.extensions_mut().insert(CaughtPanic);
            response
        }
    }
}
