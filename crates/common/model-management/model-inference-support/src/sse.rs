//! 共享的SSE 分帧与 HTTP 响应读取。
mod decoder;

use crate::{protocol_failure, status_failure};
use bytes::Bytes;
use core_contracts::{CallContext, ErrorCategory, ModelFailure, ModelFailureDetail};
use http::{Response, header};
use http_body_util::{BodyExt, LengthLimitError};
use hyper::body::{Body, Incoming};
use std::{
    error::Error,
    future::Future,
    time::{Duration, Instant},
};
use tokio::time::Instant as TokioInstant;

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(480);

#[derive(Clone, Copy)]
pub struct SseTimers {
    pub first_content: TokioInstant,
    read_idle: Duration,
}

impl SseTimers {
    pub fn start() -> Self {
        Self {
            first_content: TokioInstant::now() + STREAM_IDLE_TIMEOUT,
            read_idle: STREAM_IDLE_TIMEOUT,
        }
    }

    pub fn from_durations(first_content: Duration, read_idle: Duration) -> Self {
        Self {
            first_content: TokioInstant::now() + first_content,
            read_idle,
        }
    }
}

/// The codec decides which decoded events contain actual model content.
struct SseEvent<T> {
    value: Option<T>,
    has_content: bool,
}

/// Protocol-independent SSE framing under the call's cancellation and deadline.
struct SseBody<B> {
    body: B,
    unread: Bytes,
    decoder: decoder::Decoder,
    first_content: Option<TokioInstant>,
    last_frame: TokioInstant,
    read_idle: Duration,
}

impl<B> SseBody<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    fn new(body: B, timers: SseTimers) -> Self {
        Self {
            body,
            unread: Bytes::new(),
            decoder: decoder::Decoder::default(),
            first_content: Some(timers.first_content),
            last_frame: TokioInstant::now(),
            read_idle: timers.read_idle,
        }
    }

    #[cfg(test)]
    async fn next<T>(
        &mut self,
        context: &CallContext,
        mut receive: impl FnMut(&[u8], bool) -> Result<SseEvent<T>, ModelFailure>,
    ) -> Result<Option<T>, ModelFailure> {
        self.next_named(context, |bytes, event| {
            receive(bytes, event == Some("error"))
        })
        .await
    }

    async fn next_named<T>(
        &mut self,
        context: &CallContext,
        mut receive: impl FnMut(&[u8], Option<&str>) -> Result<SseEvent<T>, ModelFailure>,
    ) -> Result<Option<T>, ModelFailure> {
        loop {
            check_active(context)?;
            if self
                .first_content
                .is_some_and(|deadline| TokioInstant::now() >= deadline)
            {
                return Err(stream_timeout(true));
            }
            let decoded = self
                .decoder
                .next_named(&mut self.unread, |bytes, event| Ok(receive(bytes, event)))
                .map_err(protocol_failure)?;
            if let Some(event) = decoded.transpose()? {
                if event.has_content {
                    self.first_content = None;
                }
                if let Some(value) = event.value {
                    return Ok(Some(value));
                }
            }
            if !self.unread.is_empty() {
                continue;
            }
            let idle = self.last_frame + self.read_idle;
            let deadline = self.first_content.map_or(idle, |first| first.min(idle));
            let frame = crate::sse::within_call(context, async {
                tokio::select! {
                    biased;
                    frame = self.body.frame() =>
                        frame.transpose().map_err(|error| response_read_failure(error.into())),
                    () = tokio::time::sleep_until(deadline) => Err(stream_timeout(self.first_content==Some(deadline))),
                }
            })
            .await?;
            let Some(frame) = frame else {
                return Ok(None);
            };
            if let Ok(bytes) = frame.into_data()
                && !bytes.is_empty()
            {
                self.last_frame = TokioInstant::now();
                self.unread = bytes;
            }
        }
    }
}

pub fn check_active(context: &CallContext) -> Result<(), ErrorCategory> {
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled);
    }
    if Instant::now() >= context.deadline {
        return Err(ErrorCategory::Timeout);
    }
    Ok(())
}

pub async fn within_call<T, E: From<ErrorCategory>>(
    context: &CallContext,
    operation: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    if context.is_cancelled() {
        return Err(ErrorCategory::Cancelled.into());
    }
    if Instant::now() >= context.deadline {
        return Err(ErrorCategory::Timeout.into());
    }
    tokio::select! {
        biased;
        _ = context.cancellation_token.cancelled() => Err(ErrorCategory::Cancelled.into()),
        result = tokio::time::timeout_at(tokio::time::Instant::from_std(context.deadline), operation) => {
            result.map_err(|_| E::from(ErrorCategory::Timeout))?
        }
    }
}

/// Collects the body into memory. Callers may wrap it to bound collection.
pub async fn read_bytes<B>(body: B) -> Result<Bytes, ErrorCategory>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    body.collect()
        .await
        .map(|body| body.to_bytes())
        .map_err(|error| body_error(error.into()))
}

/// Checks the HTTP status and, for SSE, the response media type.
pub fn checked_body(response: Response<Incoming>, accept: &str) -> Result<Incoming, ErrorCategory> {
    if let Some(category) = status_failure(response.status()) {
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
    Ok(response.into_body())
}

fn stream_timeout(first: bool) -> ModelFailure {
    use core_contracts::{ModelFailureCause, ModelFailureStage};
    ModelFailure::from(ErrorCategory::Timeout).with_diagnostics(
        core_contracts::ModelFailureDiagnostics {
            stage: Some(ModelFailureStage::ResponseBody),
            cause: Some(if first {
                ModelFailureCause::FirstTokenTimeout
            } else {
                ModelFailureCause::StreamIdleTimeout
            }),
            ..Default::default()
        },
    )
}

pub fn response_read_failure(error: Box<dyn Error + Send + Sync>) -> ModelFailure {
    if error.is::<LengthLimitError>() {
        return ErrorCategory::ResourceExhausted.into();
    }
    let diagnostics = crate::observation::io_diagnostics(
        core_contracts::ModelFailureStage::ResponseBody,
        error.as_ref(),
    );
    crate::observation::record_io_error("response_body", error.as_ref());
    ModelFailure::from_detail(ModelFailureDetail::Truncated).with_diagnostics(diagnostics)
}

pub async fn read_response_bytes<B>(body: B) -> Result<Bytes, ModelFailure>
where
    B: Body<Data = Bytes>,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    body.collect()
        .await
        .map(|body| body.to_bytes())
        .map_err(|error| response_read_failure(error.into()))
}

pub fn body_error(error: Box<dyn Error + Send + Sync>) -> ErrorCategory {
    if error.is::<LengthLimitError>() {
        ErrorCategory::ResourceExhausted
    } else {
        crate::observation::record_io_error("response_body", error.as_ref());
        ErrorCategory::Unavailable
    }
}

/// Pulls one frame at a time. The caller classifies content for the first-token timer.
pub fn body_frames<'a, B>(
    body: B,
    context: CallContext,
    timers: SseTimers,
    has_content: fn(&model_access_contracts::inference::Frame) -> bool,
) -> crate::WireFrames<'a>
where
    B: Body<Data = Bytes> + Send + Unpin + 'a,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    Box::pin(futures_util::stream::unfold(
        Some((SseBody::new(body, timers), context)),
        move |state| async move {
            let (mut body, context) = state?;
            let waiting_for_content = body.first_content.is_some();
            match body
                .next_named(&context, |data, event| {
                    let frame = model_access_contracts::inference::Frame {
                        event: event.map(str::to_owned),
                        data: data.to_vec(),
                    };
                    Ok(SseEvent {
                        has_content: waiting_for_content && has_content(&frame),
                        value: Some(frame),
                    })
                })
                .await
            {
                Ok(Some(frame)) => {
                    crate::observation::record_sse_frame(
                        waiting_for_content && body.first_content.is_none(),
                    );
                    Some((Ok(frame), Some((body, context))))
                }
                Ok(None) => None,
                Err(failure) => Some((Err(failure), None)),
            }
        },
    ))
}

#[cfg(test)]
#[path = "../tests/unit/sse.rs"]
mod tests;
