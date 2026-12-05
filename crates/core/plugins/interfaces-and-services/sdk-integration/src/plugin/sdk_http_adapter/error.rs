//! HTTP failures produced while adapting A to B.
use super::json::{self, ResponseLimits};
use agent_plugin_http::{ApiError, ApiErrorCode, StatusCode, header};
use axum::{
    body::{Body, Bytes},
    http::HeaderMap,
    response::{IntoResponse, Response},
};

use http_body_util::{BodyExt, BodyStream, Limited, StreamBody};
use std::{convert::Infallible, io::Read};

pub(super) fn response(status: StatusCode) -> Response {
    let (code, reason, message) = match status {
        StatusCode::BAD_REQUEST => (
            ApiErrorCode::InvalidRequest,
            "invalid_request",
            "Invalid request parameters",
        ),
        StatusCode::CONFLICT => (
            ApiErrorCode::Conflict,
            "conflict",
            "Request conflicts with the current state",
        ),
        StatusCode::PAYLOAD_TOO_LARGE => (
            ApiErrorCode::InvalidRequest,
            "payload_too_large",
            "Request body is too large",
        ),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => (
            ApiErrorCode::InvalidRequest,
            "unsupported_media_type",
            "Unsupported request media type",
        ),
        StatusCode::BAD_GATEWAY => (
            ApiErrorCode::ServerError,
            "invalid_target_response",
            "Invalid target response",
        ),
        StatusCode::GATEWAY_TIMEOUT => (
            ApiErrorCode::GatewayTimeout,
            "gateway_timeout",
            "Target response timed out",
        ),
        StatusCode::LOOP_DETECTED => (
            ApiErrorCode::ServerError,
            "forwarding_loop",
            "HTTP forwarding loop detected",
        ),
        StatusCode::UNAUTHORIZED => (
            ApiErrorCode::Unauthorized,
            "unauthorized",
            "Unauthorized request",
        ),
        StatusCode::FORBIDDEN => (ApiErrorCode::Forbidden, "forbidden", "Forbidden request"),
        StatusCode::NOT_FOUND => (ApiErrorCode::NotFound, "not_found", "Resource not found"),
        StatusCode::GONE => (
            ApiErrorCode::ResourceGone,
            "gone",
            "Resource no longer available",
        ),
        StatusCode::SERVICE_UNAVAILABLE => (
            ApiErrorCode::ServiceUnavailable,
            "unavailable",
            "Service unavailable",
        ),
        status if status.is_client_error() => (
            ApiErrorCode::InvalidRequest,
            "invalid_request",
            "Invalid request",
        ),
        _ => (
            ApiErrorCode::ServerError,
            "mapping_failed",
            "HTTP adapter mapping failed",
        ),
    };
    ApiError::new(status, code, message)
        .map(|error| error.with_error_code(format!("http_adapter.{reason}")))
        .unwrap_or_else(|_| ApiError::internal("HTTP adapter returned an unsupported error"))
        .into_response()
}

enum ContentCoding {
    Identity,
    Gzip,
    Opaque,
}

impl ContentCoding {
    fn from_headers(headers: &HeaderMap) -> Self {
        let mut values = headers.get_all(header::CONTENT_ENCODING).iter();
        let Some(first) = values.next() else {
            return Self::Identity;
        };
        // Unknown or stacked codings pass through untouched, including their stream and trailers.
        if values.next().is_some() {
            return Self::Opaque;
        }
        match first.to_str().map(str::trim) {
            Ok(s) if s.eq_ignore_ascii_case("identity") => Self::Identity,
            Ok(s) if s.eq_ignore_ascii_case("gzip") || s.eq_ignore_ascii_case("x-gzip") => {
                Self::Gzip
            }
            _ => Self::Opaque,
        }
    }
}

async fn valid_gzip_envelope(wire: Bytes, limit: usize) -> bool {
    // Read through EOF to validate the gzip checksum. Limit decoded bytes independently of wire size.
    tokio::task::spawn_blocking(move || {
        let decoder = flate2::read::MultiGzDecoder::new(wire.as_ref());
        let mut decoded = Vec::new();
        decoder
            .take(limit as u64 + 1)
            .read_to_end(&mut decoded)
            .is_ok()
            && decoded.len() <= limit
            && is_sdk_envelope(&decoded)
    })
    .await
    .unwrap_or(false)
}

// Preserve SDK envelopes, including those assembled by custom mappers.
pub(super) async fn normalize(mut original: Response, stream_sdk_errors: bool) -> Response {
    let status = original.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return original;
    }

    if stream_sdk_errors && json::is_json(original.headers()) {
        if original.headers().contains_key(header::TRAILER) {
            // An exact size hint makes Axum add Content-Length and prevents HTTP/1.1 trailers.
            original.headers_mut().remove(header::CONTENT_LENGTH);
            return original.map(|body| Body::new(StreamBody::new(BodyStream::new(body))));
        }
        return original;
    }
    let coding = ContentCoding::from_headers(original.headers());
    if matches!(coding, ContentCoding::Opaque) {
        return original;
    }
    let (mut parts, body) = original.into_parts();
    if json::is_json(&parts.headers) {
        let limits = ResponseLimits::default();
        let collect = Limited::new(body, limits.max_bytes).collect();
        if let Ok(Ok(collected)) = tokio::time::timeout(limits.read_timeout, collect).await {
            let trailers = collected.trailers().cloned();
            let bytes = collected.to_bytes();
            // A malformed gzip stream, an oversized payload, or invalid JSON gets the standard error.
            let valid = if matches!(coding, ContentCoding::Gzip) {
                valid_gzip_envelope(bytes.clone(), limits.max_bytes).await
            } else {
                is_sdk_envelope(&bytes)
            };
            if valid {
                let body = match trailers {
                    Some(trailers) => {
                        // HTTP/1.1 needs chunked framing to transmit trailers.
                        parts.headers.remove(header::CONTENT_LENGTH);
                        let stream =
                            futures_util::stream::once(async move { Ok::<_, Infallible>(bytes) });
                        Body::new(
                            Body::from_stream(stream)
                                .with_trailers(async move { Some(Ok(trailers)) }),
                        )
                    }
                    None => Body::from(bytes),
                };
                return Response::from_parts(parts, body);
            }
        }
    }

    let mut mapped = response(status);
    // A 416 Content-Range describes the resource, not the error body.
    let range = parts.headers.remove(header::CONTENT_RANGE);
    json::clear_body_headers(&mut parts.headers);
    for name in [header::ETAG, header::LAST_MODIFIED, header::ACCEPT_RANGES] {
        parts.headers.remove(name);
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE
        && let Some(range) = range
    {
        parts.headers.insert(header::CONTENT_RANGE, range);
    }
    // Preserve repeated fields, including challenges and cookies.
    for name in parts.headers.keys() {
        mapped.headers_mut().remove(name);
        for value in parts.headers.get_all(name) {
            mapped.headers_mut().append(name, value.clone());
        }
    }
    mapped
}

// Match the Rust SDK's ErrorEnvelope and ErrorBody without linking the client runtime.
// Deserialize the original bytes so duplicate envelope fields are rejected by Serde.
fn is_sdk_envelope(bytes: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Envelope {
        #[serde(rename = "error", deserialize_with = "deserialize_object")]
        _error: ErrorBody,
    }

    #[derive(serde::Deserialize)]
    struct ErrorBody {
        #[serde(rename = "code")]
        _code: String,
        #[serde(rename = "error_code")]
        _error_code: Option<String>,
        #[serde(rename = "message")]
        _message: String,
        #[serde(rename = "details")]
        _details: Option<serde_json::Value>,
    }

    let mut input = serde_json::Deserializer::from_slice(bytes);
    deserialize_object::<_, Envelope>(&mut input).is_ok() && input.end().is_ok()
}

// Derived struct visitors also accept positional arrays. Only expose the map path here.
fn deserialize_object<'de, D, T>(input: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct Object<T>(std::marker::PhantomData<T>);

    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }

    input.deserialize_map(Object(std::marker::PhantomData))
}
