use crate::{
    ApiError, ApiErrorCode, StatusCode,
    api_error::{FieldSegment, Validation},
};
use axum::{
    extract::{
        self, FromRequest, FromRequestParts, MatchedPath, OptionalFromRequest,
        OptionalFromRequestParts, Request,
        path::ErrorKind,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{Extensions, Uri, request::Parts},
    response::{IntoResponse, Response},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_path_to_error::{Error as FieldError, Segment};
use std::error::Error;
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

fn invalid(route: Option<&MatchedPath>, fallback: &'static str, details: Validation) -> Response {
    invalid_with_code(route, fallback, details, None)
}

fn invalid_with_code(
    route: Option<&MatchedPath>,
    fallback: &'static str,
    details: Validation,
    error_code: Option<&str>,
) -> Response {
    let code = error_code.map_or_else(
        || ApiErrorCode::InvalidRequest.default_error_code(route.map_or("", MatchedPath::as_str)),
        str::to_owned,
    );
    let message = if matches!(details.expected, Some(Value::Array(_))) {
        "Invalid option"
    } else {
        fallback
    };
    details.into_error(code, message).into_response()
}

fn path_details(field: Option<&str>, expected: Option<&str>) -> Validation {
    Validation {
        message: expected.map(|_| "Invalid type"),
        path: Validation::field_path(field),
        expected: expected.map(Value::from),
    }
}

// Serde renders one, two and three or more choices differently. Only read
// the final, bounded list of identifiers, never the rejected value.
fn enum_options(message: &str) -> Option<Value> {
    let (_, suffix) = message
        .strip_prefix("unknown variant `")?
        .rsplit_once("`, expected ")?;
    if suffix.len() > 2048 {
        return None;
    }
    let (choices, separator) = match suffix.strip_prefix("one of ") {
        Some(list) => (list, ", "),
        None => (suffix, " or "),
    };
    let names = choices
        .split(separator)
        .map(|item| {
            let name = item.strip_prefix('`')?.strip_suffix('`')?;
            valid_key(name).then(|| Value::from(name))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Value::Array(names))
}

// Axum wraps serde_path_to_error for both JSON and query strings. Inspect the
// existing rejection so deserialization and custom validators only run once.
fn serde_details<E: Error + 'static>(mut error: &(dyn Error + 'static)) -> Validation {
    let failure = loop {
        if let Some(failure) = error.downcast_ref::<FieldError<E>>() {
            break failure;
        }
        let Some(source) = error.source() else {
            return Validation::default();
        };
        error = source;
    };

    let mut info = Validation::default();
    if failure.path().to_string().len() > 256 {
        return info;
    }
    for segment in failure.path().iter() {
        match segment {
            Segment::Map { key } if valid_key(key) => {
                info.path.push(FieldSegment::Key(key.clone()))
            }
            Segment::Seq { index } => info.path.push(FieldSegment::Index(*index)),
            _ => return Validation::default(),
        }
    }

    // Serde reports a missing field on its parent. Extract only the field
    // identifier and known type names. Never return the underlying error text.
    let message = failure.inner().to_string();
    let message = message
        .rsplit_once(" at line ")
        .filter(|(_, suffix)| {
            suffix.split_once(" column ").is_some_and(|(line, column)| {
                line.parse::<usize>().is_ok() && column.parse::<usize>().is_ok()
            })
        })
        .map_or(message.as_str(), |(text, _)| text);
    if let Some(key) = message
        .strip_prefix("missing field `")
        .and_then(|s| s.strip_suffix('`'))
        .filter(|key| valid_key(key))
    {
        info.path.push(FieldSegment::Key(key.to_owned()));
        info.message = Some("Required");
    } else if message.starts_with("invalid type: ") {
        info.message = Some("Invalid type");
        info.expected = expected_type(message).map(Value::from);
    } else {
        info.expected = enum_options(message);
    }
    info
}

fn expected_type(message: &str) -> Option<&str> {
    let (_, ty) = message.rsplit_once(", expected ")?;
    match ty {
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128"
        | "isize" | "f32" | "f64" => Some(ty),
        "a boolean" | "bool" => Some("bool"),
        "a string" => Some("string"),
        "a sequence" => Some("array"),
        "a map" => Some("object"),
        _ => None,
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}

fn path_error(error: PathRejection, extensions: &Extensions) -> Response {
    if error.status() != StatusCode::BAD_REQUEST {
        return error.into_response();
    }
    let route = extensions.get::<MatchedPath>();
    let capture = |index| {
        route?
            .as_str()
            .split('/')
            .filter_map(|segment| {
                let name = segment.strip_prefix('{')?.strip_suffix('}')?;
                Some(name.trim_start_matches('*'))
            })
            .nth(index)
    };
    let info = match &error {
        PathRejection::FailedToDeserializePathParams(failure) => match failure.kind() {
            ErrorKind::ParseErrorAtKey {
                key, expected_type, ..
            } => path_details(Some(key), Some(expected_type)),
            ErrorKind::ParseErrorAtIndex {
                index,
                expected_type,
                ..
            } => path_details(capture(*index), Some(expected_type)),
            ErrorKind::ParseError { expected_type, .. } => {
                path_details(capture(0), Some(expected_type))
            }
            ErrorKind::DeserializeError { key, message, .. } => Validation {
                expected: enum_options(message),
                ..path_details(Some(key), None)
            },
            ErrorKind::Message(message) => Validation {
                expected: enum_options(message),
                ..path_details(capture(0).filter(|_| capture(1).is_none()), None)
            },
            ErrorKind::InvalidUtf8InPathParam { key } => path_details(Some(key), None),
            _ => Validation::default(),
        },
        _ => Validation::default(),
    };
    invalid(route, "Invalid path parameters", info)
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
        Self::try_from_uri(&parts.uri).map_err(|error| {
            invalid(
                parts.extensions.get(),
                "Invalid query parameters",
                serde_details::<serde::de::value::Error>(&error),
            )
        })
    }
}

fn json_error(error: JsonRejection, route: Option<&MatchedPath>) -> Response {
    json_error_with_code(error, route, None)
}

fn json_error_with_code(
    error: JsonRejection,
    route: Option<&MatchedPath>,
    invalid_request_code: Option<&str>,
) -> Response {
    match error {
        JsonRejection::JsonDataError(error) => invalid_with_code(
            route,
            "Invalid JSON request body",
            serde_details::<serde_json::Error>(&error),
            invalid_request_code,
        ),
        JsonRejection::JsonSyntaxError(_) => invalid_with_code(
            route,
            "Invalid JSON request body",
            Validation::default(),
            invalid_request_code,
        ),
        other => {
            let status = other.status();
            let (reason, message) = match status {
                StatusCode::BAD_REQUEST => {
                    return invalid_with_code(
                        route,
                        "Failed to read JSON request body",
                        Validation::default(),
                        invalid_request_code,
                    );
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

impl<T: DeserializeOwned> Json<T> {
    /// Parses a JSON request and uses the supplied error code for body validation failures.
    ///
    /// This is useful for nested resources whose transport-level validation errors belong to a
    /// more specific SDK namespace than the route's first path segment.
    pub async fn from_request_with_error_code<S: Send + Sync>(
        req: Request,
        state: &S,
        invalid_request_code: &str,
    ) -> Result<Self, Response> {
        let route = req.extensions().get::<MatchedPath>().cloned();
        <axum::Json<T> as FromRequest<S>>::from_request(req, state)
            .await
            .map(|value| Self(value.0))
            .map_err(|error| {
                json_error_with_code(error, route.as_ref(), Some(invalid_request_code))
            })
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
    /// Decodes a size-limited body with the same field diagnostics as the JSON extractor.
    pub fn decode(bytes: &[u8], error_code: &str) -> Result<T, ApiError> {
        Self::from_bytes(bytes).map(|json| json.0).map_err(|error| {
            let details = serde_details::<serde_json::Error>(&error);
            let message = match &details.expected {
                Some(Value::Array(_)) => "Invalid option",
                Some(Value::String(ty)) if matches!(ty.as_str(), "f32" | "f64") => {
                    "Invalid type: expected number"
                }
                _ => "Invalid JSON request body",
            };
            details.into_error(error_code, message)
        })
    }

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
