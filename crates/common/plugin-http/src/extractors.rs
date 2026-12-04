use crate::{ApiError, ApiErrorCode, StatusCode};
use axum::{
    extract::{
        self, FromRequest, FromRequestParts, MatchedPath, OptionalFromRequest,
        OptionalFromRequestParts, Request,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{Extensions, Uri, request::Parts},
    response::{IntoResponse, Response},
};
use serde::{Serialize, de::DeserializeOwned};
use std::ops::{Deref, DerefMut};

/// Extracts typed path captures, reporting invalid client input in the SDK error format.
#[derive(Debug)]
pub struct Path<T>(pub T);

/// Deserializes the query string, reporting invalid client input in the SDK error format.
#[derive(Debug, Clone, Copy, Default)]
pub struct Query<T>(pub T);

/// Extracts or returns a JSON body. Malformed JSON and mismatched input types produce SDK errors.
#[derive(Debug, Clone, Copy, Default)]
pub struct Json<T>(pub T);

macro_rules! deref_inner {
    ($name:ident) => {
        impl<T> Deref for $name<T> {
            type Target = T;
            fn deref(&self) -> &T {
                &self.0
            }
        }
        impl<T> DerefMut for $name<T> {
            fn deref_mut(&mut self) -> &mut T {
                &mut self.0
            }
        }
    };
}
deref_inner!(Path);
deref_inner!(Query);
deref_inner!(Json);

fn invalid(route: Option<&MatchedPath>, message: &'static str) -> Response {
    let code =
        ApiErrorCode::InvalidRequest.default_error_code(route.map_or("", MatchedPath::as_str));
    ApiError::invalid_request(code, message).into_response()
}

fn path_error(error: PathRejection, extensions: &Extensions) -> Response {
    if error.status() == StatusCode::BAD_REQUEST {
        invalid(extensions.get(), "Invalid path parameters")
    } else {
        error.into_response()
    }
}

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for Path<T> {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        <extract::Path<T> as FromRequestParts<S>>::from_request_parts(parts, state)
            .await
            .map(|v| Self(v.0))
            .map_err(|e| path_error(e, &parts.extensions))
    }
}

impl<S: Send + Sync, T: DeserializeOwned + Send + 'static> OptionalFromRequestParts<S> for Path<T> {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Option<Self>, Response> {
        Option::<extract::Path<T>>::from_request_parts(parts, state)
            .await
            .map(|v| v.map(|v| Self(v.0)))
            .map_err(|e| path_error(e, &parts.extensions))
    }
}

impl<T: DeserializeOwned> Query<T> {
    /// Parses the query from a URI outside the handler extraction flow.
    pub fn try_from_uri(uri: &Uri) -> Result<Self, QueryRejection> {
        extract::Query::try_from_uri(uri).map(|v| Self(v.0))
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Query<T> {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Response> {
        Self::try_from_uri(&parts.uri)
            .map_err(|_| invalid(parts.extensions.get(), "Invalid query parameters"))
    }
}

fn json_error(error: JsonRejection, route: Option<&MatchedPath>) -> Response {
    match error {
        JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => {
            invalid(route, "Invalid JSON request body")
        }
        other => {
            let status = other.status();
            let (reason, message) = match status {
                StatusCode::BAD_REQUEST => {
                    return invalid(route, "Failed to read JSON request body");
                }
                StatusCode::UNSUPPORTED_MEDIA_TYPE => (
                    "http.unsupported_media_type",
                    "Unsupported request media type",
                ),
                StatusCode::PAYLOAD_TOO_LARGE => {
                    ("http.payload_too_large", "Request body is too large")
                }
                _ => return other.into_response(),
            };
            ApiError::new(status, ApiErrorCode::InvalidRequest, message)
                .map(|error| error.with_error_code(reason))
                .unwrap_or_else(|_| ApiError::internal("Invalid request error status"))
                .into_response()
        }
    }
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = Response;
    async fn from_request(req: Request, state: &S) -> Result<Self, Response> {
        let route = req.extensions().get::<MatchedPath>().cloned();
        <axum::Json<T> as FromRequest<S>>::from_request(req, state)
            .await
            .map(|v| Self(v.0))
            .map_err(|e| json_error(e, route.as_ref()))
    }
}

impl<S: Send + Sync, T: DeserializeOwned> OptionalFromRequest<S> for Json<T> {
    type Rejection = Response;
    async fn from_request(req: Request, state: &S) -> Result<Option<Self>, Response> {
        let route = req.extensions().get::<MatchedPath>().cloned();
        Option::<axum::Json<T>>::from_request(req, state)
            .await
            .map(|v| v.map(|v| Self(v.0)))
            .map_err(|e| json_error(e, route.as_ref()))
    }
}

impl<T: DeserializeOwned> Json<T> {
    /// Deserializes JSON bytes outside the handler extraction flow.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, JsonRejection> {
        axum::Json::from_bytes(bytes).map(|v| Self(v.0))
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}
