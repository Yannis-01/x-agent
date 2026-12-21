//! 核心写接口的 JSON 解码与统一错误响应。

use crate::{
    ErrorResponse,
    service::{ShutdownSignal, wait_for_shutdown},
};
use axum::{
    Json,
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;

pub(crate) struct WriteJson<T>(pub T);

/// 使用 Axum 的原 JSON 解析及正文限额，仅在进入请求处理前允许停机中断。
pub(crate) struct ShutdownJson<T>(pub T);

pub(crate) enum ReadError {
    Decode(JsonRejection),
    Shutdown,
}

impl IntoResponse for ReadError {
    fn into_response(self) -> Response {
        match self {
            Self::Decode(error) => error.into_response(),
            Self::Shutdown => shutdown_error().into_response(),
        }
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ShutdownJson<T> {
    type Rejection = ReadError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let shutdown = request.extensions().get::<ShutdownSignal>().cloned();
        // 正文未完成时尚无写事务。解析完成后，处理器按原路径完成持久化。
        tokio::select! {
            biased;
            () = wait_for_shutdown(shutdown) => Err(ReadError::Shutdown),
            result = Json::<T>::from_request(request, state) => {
                result.map(|Json(value)| Self(value)).map_err(ReadError::Decode)
            }
        }
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for WriteJson<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let path = request.uri().path();
        let sdk = path.starts_with("/api/v1/") || path.starts_with("/api/v2/");
        ShutdownJson::<T>::from_request(request, state)
            .await
            .map(|ShutdownJson(value)| Self(value))
            .map_err(|error| {
                let ReadError::Decode(error) = error else {
                    return shutdown_error();
                };
                let status = match error.status() {
                    StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
                    status => status,
                };
                // JSON 解码错误可能包含客户端提交的字段名或内容，响应使用固定详情。
                (
                    status,
                    Json(
                        ErrorResponse::new("validation", "invalid JSON request body", false)
                            .with_status(status),
                    ),
                )
            })
            .map_err(|(status, Json(problem))| {
                if sdk {
                    agent_plugin_http::ApiError::from(problem).into_response()
                } else {
                    (status, Json(problem)).into_response()
                }
            })
    }
}

fn shutdown_error() -> (StatusCode, Json<ErrorResponse>) {
    let status = StatusCode::SERVICE_UNAVAILABLE;
    (
        status,
        Json(
            ErrorResponse::new("unavailable", "local service is shutting down", true)
                .with_status(status),
        ),
    )
}
