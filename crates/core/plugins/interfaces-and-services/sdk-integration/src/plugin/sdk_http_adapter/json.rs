use super::{error, target::MappedTarget};
use agent_plugin_http::{Json, Path, Query, StatusCode, header};
use axum::{
    body::{Body, to_bytes},
    extract::{FromRequest, Request},
    http::{HeaderMap, response::Parts},
    response::{IntoResponse, Response},
};
use futures_util::future::BoxFuture;
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, time::Duration};

/// Parameters produced by a request mapper for the target plugin route.
pub struct TargetRequest<Q = (), B = ()> {
    /// Unencoded values for named captures in the target path template.
    pub path: BTreeMap<&'static str, String>,
    /// Query fields to URL-encode. A sequence of pairs can represent repeated keys.
    pub query: Q,
    /// Optional value to serialize as the target request body.
    pub body: Option<B>,
}

impl TargetRequest {
    /// Starts a mapping with no capture overrides, query parameters, or body.
    pub fn empty() -> Self {
        Self {
            path: BTreeMap::new(),
            query: (),
            body: None,
        }
    }
}

impl<Q, B> TargetRequest<Q, B> {
    /// Sets or replaces the value for one target path capture.
    pub fn path(mut self, name: &'static str, value: String) -> Self {
        self.path.insert(name, value);
        self
    }

    /// Replaces the complete target query.
    pub fn query<T>(self, query: T) -> TargetRequest<T, B> {
        TargetRequest {
            path: self.path,
            query,
            body: self.body,
        }
    }

    /// Sets the JSON body to send to the target.
    pub fn body<T>(self, body: T) -> TargetRequest<Q, T> {
        TargetRequest {
            path: self.path,
            query: self.query,
            body: Some(body),
        }
    }
}

/// Convenience for mappings that put all output fields in B's body.
pub fn request<P, Q, I, O>(
    request: Request,
    map: fn(P, Q, I) -> O,
) -> BoxFuture<'static, Result<Request, Response>>
where
    P: DeserializeOwned + Send + 'static,
    Q: DeserializeOwned + Send + 'static,
    I: DeserializeOwned + Send + 'static,
    O: Serialize + 'static,
{
    request_to(request, move |p, q, i| {
        TargetRequest::empty().body(map(p, q, i))
    })
}

/// Extract path, query, and JSON body together. For a subset, use [`request_from`].
pub fn request_to<P, Q, I, TQ, B>(
    request: Request,
    map: impl FnOnce(P, Q, I) -> TargetRequest<TQ, B> + Send + 'static,
) -> BoxFuture<'static, Result<Request, Response>>
where
    P: DeserializeOwned + Send + 'static,
    Q: DeserializeOwned + Send + 'static,
    I: DeserializeOwned + Send + 'static,
    TQ: Serialize,
    B: Serialize,
{
    request_from(
        request,
        move |(Path(p), Query(q), Json(i)): (Path<P>, Query<Q>, Json<I>)| map(p, q, i),
    )
}

/// Extract only the inputs the mapping declares. Use `()` for no inputs,
/// `Query<Q>` for a query-only request, or a tuple such as `(Path<P>, Json<I>)`.
/// As in an Axum handler, an extractor that reads the body comes last.
pub fn request_from<Inputs, Marker, TQ, B>(
    request: Request,
    map: impl FnOnce(Inputs) -> TargetRequest<TQ, B> + Send + 'static,
) -> BoxFuture<'static, Result<Request, Response>>
where
    Inputs: FromRequest<(), Marker> + Send + 'static,
    TQ: Serialize,
    B: Serialize,
{
    Box::pin(async move {
        let (mut parts, body) = request.into_parts();
        let extracted = Inputs::from_request(Request::from_parts(parts.clone(), body), &())
            .await
            .map_err(IntoResponse::into_response);
        let input = match extracted {
            Ok(input) => input,
            Err(response) => {
                let streaming = parts.extensions.get::<super::StreamSdkErrors>().is_some();
                return Err(error::normalize(response, streaming).await);
            }
        };
        let target = map(input);
        let query = serde_urlencoded::to_string(target.query)
            .map_err(|_| error::response(StatusCode::INTERNAL_SERVER_ERROR))?;
        parts.extensions.insert(MappedTarget {
            path: target.path,
            query,
        });
        clear_body_headers(&mut parts.headers);
        let body = match target.body {
            Some(value) => {
                let mapped = Json(value).into_response();
                if !mapped.status().is_success() {
                    return Err(error::response(mapped.status()));
                }
                parts.headers.insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("application/json"),
                );
                mapped.into_body()
            }
            None => Body::empty(),
        };
        Ok(Request::from_parts(parts, body))
    })
}

pub(super) fn clear_body_headers(headers: &mut HeaderMap) {
    for name in [
        "content-type",
        "content-length",
        "content-encoding",
        "content-language",
        "content-location",
        "content-range",
        "transfer-encoding",
        "trailer",
        "content-md5",
        "digest",
        "content-digest",
        "repr-digest",
    ] {
        headers.remove(name);
    }
}

/// Bounds the resources used to read a target response for JSON conversion.
#[derive(Clone, Copy)]
pub struct ResponseLimits {
    /// Maximum number of response body bytes to buffer. Defaults to 16 MiB.
    pub max_bytes: usize,
    /// Maximum time to collect the entire response body. Defaults to 300 seconds.
    pub read_timeout: Duration,
}

impl Default for ResponseLimits {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024 * 1024,
            read_timeout: Duration::from_secs(300),
        }
    }
}

/// Maps a complete JSON response using the default [`ResponseLimits`].
pub fn response<I, O>(response: Response, map: fn(I) -> O) -> BoxFuture<'static, Response>
where
    I: DeserializeOwned + Send + 'static,
    O: Serialize + 'static,
{
    response_with_limits(response, map, ResponseLimits::default())
}

/// Maps a complete JSON body under the supplied read limits, preserving its HTTP status on success.
/// An invalid, oversized, 204, 205, or 206 response yields 502. A body read timeout yields 504.
pub fn response_with_limits<I, O>(
    response: Response,
    map: fn(I) -> O,
    limits: ResponseLimits,
) -> BoxFuture<'static, Response>
where
    I: DeserializeOwned + Send + 'static,
    O: Serialize + 'static,
{
    Box::pin(async move {
        let (parts, body) = response.into_parts();
        if matches!(
            parts.status,
            StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT | StatusCode::PARTIAL_CONTENT
        ) {
            return error::response(StatusCode::BAD_GATEWAY);
        }
        match read_json(&parts.headers, body, limits).await {
            Ok(value) => replace_json(parts, map(value)),
            Err(status) => error::response(status),
        }
    })
}

pub(super) fn is_json(headers: &HeaderMap) -> bool {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<mime::Mime>().ok());
    content_type.is_some_and(|m| {
        m.type_() == mime::APPLICATION
            && (m.subtype() == mime::JSON || m.suffix() == Some(mime::JSON))
    })
}

async fn read_json<I: DeserializeOwned>(
    headers: &HeaderMap,
    body: Body,
    limits: ResponseLimits,
) -> Result<I, StatusCode> {
    if !is_json(headers) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let bytes = tokio::time::timeout(limits.read_timeout, to_bytes(body, limits.max_bytes))
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_GATEWAY)
}

fn item_range_len(range: &str) -> Option<usize> {
    fn decimal(value: &str) -> Option<u64> {
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse().ok()
    }
    let (unit, range) = range.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("items") {
        return None;
    }
    let (bounds, total) = range.split_once('/')?;
    let (first, last) = bounds.split_once('-')?;
    let first = decimal(first)?;
    let last = decimal(last)?;
    if total != "*" && last >= decimal(total)? {
        return None;
    }
    usize::try_from(last.checked_sub(first)?.checked_add(1)?).ok()
}

/// Unwrap a list without changing item order or count, so an item range stays valid.
pub async fn sdk_item_list<I, T>(res: Response, map: fn(I) -> Vec<T>) -> Response
where
    I: DeserializeOwned + Send + 'static,
    T: Serialize + 'static,
{
    if res.status() != StatusCode::PARTIAL_CONTENT {
        return sdk_json_ok(res, map, None).await;
    }
    let (mut parts, body) = res.into_parts();
    if parts.headers.get_all(header::CONTENT_RANGE).iter().count() != 1 {
        return error::response(StatusCode::BAD_GATEWAY);
    }
    let Some(range) = parts.headers.remove(header::CONTENT_RANGE) else {
        return error::response(StatusCode::BAD_GATEWAY);
    };
    let Some(expected) = range.to_str().ok().and_then(item_range_len) else {
        return error::response(StatusCode::BAD_GATEWAY);
    };
    let value = match read_json(&parts.headers, body, ResponseLimits::default()).await {
        Ok(value) => value,
        Err(status) => return error::response(status),
    };
    let items = map(value);
    if items.len() != expected {
        return error::response(StatusCode::BAD_GATEWAY);
    }
    let mut mapped = replace_json(parts, items);
    if mapped.status() == StatusCode::PARTIAL_CONTENT {
        mapped.headers_mut().insert(header::CONTENT_RANGE, range);
    }
    mapped
}

/// Maps a successful target response to SDK JSON with status 200.
/// A 204 or 205 requires a fallback value in `on_empty`. Use [`sdk_item_list`] for item ranges.
pub fn sdk_json_ok<I, O>(
    mut res: Response,
    map: fn(I) -> O,
    on_empty: Option<O>,
) -> BoxFuture<'static, Response>
where
    I: DeserializeOwned + Send + 'static,
    O: Serialize + 'static,
{
    if matches!(
        res.status(),
        StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT
    ) {
        let (mut parts, _) = res.into_parts();
        parts.status = StatusCode::OK;
        let mapped = match on_empty {
            Some(value) => replace_json(parts, value),
            None => error::response(StatusCode::BAD_GATEWAY),
        };
        return Box::pin(async move { mapped });
    }
    if res.status() != StatusCode::PARTIAL_CONTENT {
        *res.status_mut() = StatusCode::OK;
    }
    response(res, map)
}

fn replace_json(mut parts: Parts, value: impl Serialize) -> Response {
    let output = Json(value).into_response();
    if !output.status().is_success() {
        return error::response(output.status());
    }
    clear_body_headers(&mut parts.headers);
    for name in ["etag", "last-modified", "accept-ranges"] {
        parts.headers.remove(name);
    }
    parts.headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    Response::from_parts(parts, output.into_body())
}
