//! 固定回环地址的 HTTP 传输及请求生命周期。

use bytes::Bytes;
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{ModelFailure, ModelReply, TextOperation};
use http::{HeaderValue, Response, header};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::{
    Request,
    body::{Body, Incoming},
    client::conn::http1,
};
use hyper_util::rt::TokioIo;
use std::{
    error::Error,
    future::Future,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::net::TcpStream;

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const CANCELLATION_POLL: Duration = Duration::from_millis(10);

pub(super) async fn within_call<T, E: From<ErrorCategory>>(
    context: &CallContext,
    operation: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled.into());
    }
    if Instant::now() >= context.deadline {
        return Err(ErrorCategory::Timeout.into());
    }
    let wait_for_cancel = async {
        while !context.is_cancelled() {
            tokio::time::sleep(CANCELLATION_POLL).await;
        }
    };
    tokio::select! {
        biased;
        _ = wait_for_cancel => Err(ErrorCategory::Cancelled.into()),
        result = tokio::time::timeout_at(tokio::time::Instant::from_std(context.deadline), operation) => {
            result.map_err(|_| E::from(ErrorCategory::Timeout))?
        }
    }
}

pub(super) async fn complete(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
) -> Result<Bytes, ErrorCategory> {
    exchange(addr, bearer, payload, "application/json", read_bytes).await
}

pub(super) async fn read_bytes(body: Limited<Incoming>) -> Result<Bytes, ErrorCategory> {
    body.collect()
        .await
        .map(|body| body.to_bytes())
        .map_err(body_error)
}

pub(super) async fn stream(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
    enabled_tools: &[TextOperation],
    context: &CallContext,
) -> Result<Result<ModelReply, ModelFailure>, ErrorCategory> {
    exchange(addr, bearer, payload, "text/event-stream", |body| {
        super::protocol::streaming::consume(body, enabled_tools, context)
    })
    .await
}

async fn exchange<T, F>(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
    accept: &'static str,
    read: impl FnOnce(Limited<Incoming>) -> F,
) -> Result<T, ErrorCategory>
where
    F: Future<Output = Result<T, ErrorCategory>>,
{
    // 直接连接构造时校验的 SocketAddr，忽略代理设置，也无需 DNS 解析。
    let socket = TcpStream::connect(addr)
        .await
        .map_err(|_| ErrorCategory::Unavailable)?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| ErrorCategory::Unavailable)?;
    let mut request = Request::post("/v1/chat/completions")
        .header(header::HOST, addr.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, accept)
        .header(header::CONNECTION, "close");
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, bearer.clone());
    }
    let request = request
        .body(Full::new(payload))
        .map_err(|_| ErrorCategory::Internal)?;

    let exchange = async move {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| ErrorCategory::Unavailable)?;
        read(checked_body(response, accept)?).await
    };

    // 请求和连接在同一 Future 中驱动。取消或超时自然关闭本次连接。
    tokio::pin!(exchange, connection);
    tokio::select! {
        biased;
        result = &mut exchange => result,
        result = &mut connection => {
            result.map_err(|_| ErrorCategory::Unavailable)?;
            exchange.await
        }
    }
}

pub(super) fn checked_body(
    response: Response<Incoming>,
    accept: &str,
) -> Result<Limited<Incoming>, ErrorCategory> {
    if let Some(category) = super::protocol::status_failure(response.status()) {
        return Err(category);
    }
    if accept == "text/event-stream" {
        let mut types = response.headers().get_all(header::CONTENT_TYPE).iter();
        let matches = types.next().is_some_and(|value| {
            value.to_str().ok().is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|part| part.trim().eq_ignore_ascii_case(accept))
            })
        });
        if !matches || types.next().is_some() {
            return Err(ErrorCategory::Validation);
        }
    }
    let body = response.into_body();
    if body.size_hint().lower() > MAX_RESPONSE_BYTES as u64 {
        return Err(ErrorCategory::ResourceExhausted);
    }
    Ok(Limited::new(body, MAX_RESPONSE_BYTES))
}

pub(crate) fn body_error(error: Box<dyn Error + Send + Sync>) -> ErrorCategory {
    if error.is::<LengthLimitError>() {
        ErrorCategory::ResourceExhausted
    } else {
        ErrorCategory::Unavailable
    }
}
