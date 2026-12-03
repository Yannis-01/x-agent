//! 固定回环地址的 HTTP 传输及请求生命周期。

use bytes::Bytes;
use cac_codec_openai::streaming::{UsageMode, decode_frames, has_model_content};
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{ModelChunk, ModelFailure, ModelReply, TextOperation};
use futures_util::StreamExt;
use http::{HeaderValue, header};
use http_body_util::{Full, Limited};
use hyper::{Request, body::Incoming, client::conn::http1};
use hyper_util::rt::TokioIo;
pub(super) use model_inference_support::sse::within_call;
use model_inference_support::sse::{
    SseTimers, body_frames, check_active, checked_body, read_bytes,
};
use std::{future::Future, net::SocketAddr};
use tokio::net::TcpStream;

pub(super) async fn complete(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
) -> Result<Bytes, ErrorCategory> {
    exchange(addr, bearer, payload, "application/json", read_bytes).await
}

pub(super) async fn stream(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
    enabled_tools: &[TextOperation],
    context: &CallContext,
) -> Result<Result<ModelReply, ModelFailure>, ErrorCategory> {
    exchange(
        addr,
        bearer,
        payload,
        "text/event-stream",
        |body| async move {
            let frames = body_frames(body, context.clone(), SseTimers::start(), has_model_content);
            let mut chunks = decode_frames(frames, enabled_tools, UsageMode::Strict, || {
                check_active(context)
            });
            while let Some(chunk) = chunks.next().await {
                match chunk {
                    ModelChunk::TextDelta { text, .. } => context.emit_token(&text),
                    ModelChunk::Finish(result) => return Ok(result),
                    _ => {}
                }
            }
            Err(ErrorCategory::Unavailable)
        },
    )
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
