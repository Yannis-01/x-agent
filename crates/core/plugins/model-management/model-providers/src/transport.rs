//! 固定回环地址的 HTTP 传输及请求生命周期。

use agent_codec_openai_chat::streaming::{UsageMode, decode_frames, has_model_content};
use agent_model_inference_support::RequestBodyDebug;
use agent_model_inference_support::observation::{
    HttpAttemptStage, ModelHttpAttempt, record_response, record_send_error,
};
pub(super) use agent_model_inference_support::sse::within_call;
use agent_model_inference_support::sse::{
    SseTimers, body_frames, check_active, checked_body, read_bytes,
};
use bytes::Bytes;
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{ModelChunk, ModelChunkStream, TextOperation};
use futures_util::StreamExt;
use http::{HeaderValue, header};
use http_body_util::Full;
use hyper::{Request, body::Incoming, client::conn::http1};
use hyper_util::rt::TokioIo;
use std::{future::Future, net::SocketAddr};
use tokio::net::TcpStream;

pub(super) const CHAT_PATH: &str = "/v1/chat/completions";

pub(super) async fn complete(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
    context: &CallContext,
    debug: RequestBodyDebug,
) -> Result<Bytes, ErrorCategory> {
    exchange(
        addr,
        bearer,
        payload,
        "application/json",
        context,
        debug,
        |body| async { read_bytes(body).await.map(|bytes| (bytes, None)) },
    )
    .await
}

pub(super) fn stream<'a>(
    addr: SocketAddr,
    bearer: Option<&'a HeaderValue>,
    payload: Bytes,
    enabled_tools: &'a [TextOperation],
    context: &'a CallContext,
    debug: RequestBodyDebug,
) -> ModelChunkStream<'a> {
    Box::pin(async_stream::stream! {
        // Keep the connection inside the stream. One buffered chunk provides backpressure
        // while allowing HTTP/1 and the SSE consumer to advance in the same task.
        let (send, mut output) = tokio::sync::mpsc::channel(1);
        let exchange = exchange(
            addr, bearer, payload, "text/event-stream", context, debug, |body| async move {
                let frames = body_frames(body, context.clone(), SseTimers::start(), has_model_content);
                let mut chunks = decode_frames(frames, enabled_tools, UsageMode::Strict, || check_active(context));
                while let Some(chunk) = chunks.next().await {
                    if let ModelChunk::Finish(result) = &chunk {
                        let failure = result.as_ref().err().map(|error| error.category);
                        return Ok((chunk, failure));
                    }
                    send.send(chunk).await.map_err(|_| ErrorCategory::Cancelled)?;
                }
                Err(ErrorCategory::Unavailable)
            },
        );
        tokio::pin!(exchange);
        loop {
            tokio::select! {
                biased;
                Some(chunk) = output.recv() => yield chunk,
                terminal = &mut exchange => {
                    while let Ok(chunk) = output.try_recv() {
                        yield chunk;
                    }
                    yield terminal.unwrap_or_else(|error| ModelChunk::Finish(Err(error.into())));
                    return;
                }
            }
        }
    })
}

pub(super) fn structured<'a>(
    addr: SocketAddr,
    bearer: Option<&'a HeaderValue>,
    payload: Bytes,
    streaming: bool,
    model: String,
    context: &'a CallContext,
    debug: RequestBodyDebug,
) -> std::pin::Pin<
    Box<dyn futures_util::Stream<Item = model_access_contracts::inference::Chunk> + Send + 'a>,
> {
    use model_access_contracts::inference::{BlockHeader, Chunk, Frame};
    Box::pin(async_stream::stream! {
        let (send,mut output) = tokio::sync::mpsc::channel(1);
        let accept = if streaming {"text/event-stream"} else {"application/json"};
        let request = exchange(addr, bearer, payload, accept, context, debug, |body| async move {
            let frames: agent_model_inference_support::WireFrames<'static> = if streaming {
                body_frames(body, context.clone(), SseTimers::start(), has_model_content)
            } else {
                let data = read_bytes(body).await?.to_vec();
                Box::pin(futures_util::stream::once(async move {Ok(Frame {event: None, data})}))
            };
            let header = BlockHeader {
                attempt_id:0, message_id:None, model_request_id:None, generation:None,
                resolved_model_id:model, resolved_model_name:None, logical_model_id:None, logical_model_name:None,
            };
            let mut decoded = agent_codec_openai_chat::decode_structured_frames(
                frames, header, context.cancellation_token.clone(), streaming, UsageMode::Strict);
            while let Some(item) = decoded.next().await {
                let chunk = item.unwrap_or_else(|error|Chunk::Finish(Err(error.terminal.into())));
                if let Chunk::Finish(result) = &chunk {
                    let failure = result.as_ref().err().map(|error| error.category);
                    return Ok((chunk, failure));
                }
                send.send(chunk).await.map_err(|_|ErrorCategory::Cancelled)?;
            }
            Err(ErrorCategory::Unavailable)
        });
        tokio::pin!(request);
        loop {
            tokio::select! {
                biased;
                Some(chunk) = output.recv() => yield chunk,
                terminal = &mut request => {
                    while let Ok(chunk) = output.try_recv() { yield chunk; }
                    yield terminal.unwrap_or_else(|error|Chunk::Finish(Err(error.into())));
                    return;
                }
            }
        }
    })
}

fn send_failure(error: impl std::error::Error + 'static) -> ErrorCategory {
    record_send_error(&error);
    ErrorCategory::Unavailable
}

async fn exchange<T, F>(
    addr: SocketAddr,
    bearer: Option<&HeaderValue>,
    payload: Bytes,
    accept: &'static str,
    context: &CallContext,
    debug: RequestBodyDebug,
    read: impl FnOnce(Incoming) -> F,
) -> Result<T, ErrorCategory>
where
    F: Future<Output = Result<(T, Option<ErrorCategory>), ErrorCategory>>,
{
    let mut request = Request::post(CHAT_PATH)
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

    let mut observation = None;
    let mut status = None;
    let result = within_call(context, async {
        let observation = observation.insert(ModelHttpAttempt::start(request.method()));
        // 直接连接预先校验的 SocketAddr，忽略代理设置，也无需 DNS。
        let socket = TcpStream::connect(addr).await.map_err(send_failure)?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(send_failure)?;
        let exchange = async {
            debug.record(&request).await;
            let response = sender.send_request(request).await.map_err(send_failure)?;
            status = Some(response.status());
            observation.headers(response.status().as_u16());
            record_response(response.status().as_u16(), accept == "text/event-stream");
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
    })
    .await;
    let Some(observation) = observation else {
        return result.map(|(terminal, _)| terminal);
    };
    let failure = match &result {
        Ok((_, failure)) => *failure,
        Err(category) => Some(*category),
    };
    match (status, failure) {
        (Some(status), _) if !status.is_success() => observation.finish(),
        (Some(_), Some(category)) => observation.fail(HttpAttemptStage::Response, category),
        (None, Some(category)) => observation.fail(HttpAttemptStage::Send, category),
        (_, None) => observation.finish(),
    }
    result.map(|(terminal, _)| terminal)
}
