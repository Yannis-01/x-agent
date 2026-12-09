use super::sse_progress::{CursorEventStream, EventFrame, SseProgress};
use super::{Client, PreparedRequest, SdkError};
use futures_util::Stream;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use std::{pin::Pin, time::Duration};
pub use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub enum EventData<T> {
    Known(T),
    Json(serde_json::Value),
    Raw(String),
}

pub type EventStream<T> = Pin<Box<dyn Stream<Item = Result<EventData<T>, SdkError>> + Send>>;

#[derive(Clone, Debug)]
pub struct SseOptions {
    pub initial_retry: Duration,
    pub max_retry_delay: Duration,
    pub max_retries: Option<u32>,
    pub max_frame_bytes: usize,
    pub cancellation: Option<CancellationToken>,
    pub progress: Option<SseProgress>,
}

impl Default for SseOptions {
    fn default() -> Self {
        Self {
            initial_retry: Duration::from_secs(3),
            max_retry_delay: Duration::from_secs(30),
            max_retries: None,
            max_frame_bytes: 3 * 1024 * 1024,
            cancellation: None,
            progress: None,
        }
    }
}

impl Client {
    pub(crate) async fn sse<T: DeserializeOwned + Send + 'static>(
        &self,
        request: PreparedRequest,
        options: SseOptions,
    ) -> Result<EventStream<T>, SdkError> {
        let mut frames = self.sse_frames(request, options).await?;
        Ok(Box::pin(async_stream::stream! {
            use futures_util::StreamExt;
            while let Some(frame) = frames.next().await {
                match frame {
                    Ok(frame) => {
                        yield Ok(frame.data);
                        if let Some(acknowledgement) = frame.acknowledgement && let Err(error) = acknowledgement.apply() { yield Err(error); return; }
                    }
                    Err(error) => { yield Err(error); return; }
                }
            }
        }))
    }

    pub(crate) async fn sse_frames<T: DeserializeOwned + Send + 'static>(
        &self,
        request: PreparedRequest,
        options: SseOptions,
    ) -> Result<CursorEventStream<T>, SdkError> {
        let client = self.clone();
        let cancellation = options.cancellation.unwrap_or_default();
        let progress = options.progress.unwrap_or_default();
        let lease = progress.activate()?;
        Ok(Box::pin(async_stream::stream! {
            use futures_util::StreamExt;
            let _lease = lease;
            let mut initial_retry = options.initial_retry;
            let mut attempts = 0_u32;
            loop {
                let applied = progress.applied_cursor();
                let mut received_id = applied.clone();
                let response = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return,
                    response = client.send(&request, applied.as_deref()) => response,
                };
                let failure = match response {
                    Err(error @ (SdkError::SseCursorExpired | SdkError::SseCursorMismatch | SdkError::UnexpectedStream | SdkError::HttpStatus(http::StatusCode::UNAUTHORIZED | http::StatusCode::FORBIDDEN | http::StatusCode::BAD_REQUEST))) => { yield Err(error); return; }
                    Err(error) => Some(error),
                    Ok(response) => {
                        let mut body = response.into_data_stream();
                        let mut parser = Frames::default();
                        loop {
                            let chunk = tokio::select! {
                                biased;
                                _ = cancellation.cancelled() => return,
                                chunk = body.next() => chunk,
                            };
                            let chunk = match chunk {
                                Some(Ok(chunk)) => chunk,
                                Some(Err(error)) => break Some(error),
                                None => break None,
                            };
                            for byte in chunk {
                                if parser.after_cr { parser.after_cr = false; if byte == b'\n' { continue; } }
                                if parser.frame_bytes >= options.max_frame_bytes && !(matches!(byte, b'\r' | b'\n') && parser.line.is_empty()) {
                                    yield Err(SdkError::SseFrameTooLarge(options.max_frame_bytes)); return;
                                }
                                parser.frame_bytes = parser.frame_bytes.saturating_add(1);
                                match byte {
                                    b'\r' | b'\n' => {
                                        parser.after_cr = byte == b'\r';
                                        if let Some((data, event)) = parser.end_line(&mut received_id, &mut initial_retry) {
                                            let json: Option<serde_json::Value> = serde_json::from_str(&data).ok();
                                            if event == "server.stream_reset" {
                                                yield Err(SdkError::SseStreamReset(json.as_ref().and_then(|value| value.get("reason")).and_then(serde_json::Value::as_str).unwrap_or("event_journal_unavailable").to_owned()));
                                                return;
                                            }
                                            let cursor = if event == "server.connected" {
                                                json.as_ref().and_then(|value| value.get("cursor")).and_then(serde_json::Value::as_str).map(str::to_owned).or_else(|| received_id.clone())
                                            } else { received_id.clone() };
                                            let acknowledgement = tokio::select! {
                                                biased;
                                                _ = cancellation.cancelled() => return,
                                                acknowledgement = progress.delivered(cursor.clone()) => match acknowledgement {
                                                    Ok(acknowledgement) => acknowledgement,
                                                    Err(error) => { yield Err(error); return; }
                                                },
                                            };
                                            let data = match serde_json::from_str(&data) {
                                                Ok(known) => EventData::Known(known),
                                                Err(_) => match json { Some(json) => EventData::Json(json), None => EventData::Raw(data) },
                                            };
                                            yield Ok(EventFrame { data, event, cursor, acknowledgement });
                                        }
                                    }
                                    _ => parser.line.push(byte),
                                }
                            }
                        }
                    }
                };
                progress.reset_pending();
                if options.max_retries.is_some_and(|maximum| attempts >= maximum) {
                    if let Some(error) = failure { yield Err(error); }
                    return;
                }
                let factor = 2_u32.saturating_pow(attempts.min(32));
                let delay = initial_retry.saturating_mul(factor).min(options.max_retry_delay);
                attempts = attempts.saturating_add(1);
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }))
    }
}

#[derive(Default)]
struct Frames {
    frame_bytes: usize,
    line: Vec<u8>,
    data: Vec<String>,
    after_cr: bool,
    pending_id: Option<String>,
    event: String,
}

impl Frames {
    fn end_line(
        &mut self,
        last_id: &mut Option<String>,
        retry: &mut Duration,
    ) -> Option<(String, String)> {
        if self.line.is_empty() {
            self.frame_bytes = 0;
            if let Some(id) = self.pending_id.take() {
                *last_id = (!id.is_empty()).then_some(id);
            }
            let event = std::mem::take(&mut self.event);
            return (!self.data.is_empty()).then(|| {
                (
                    std::mem::take(&mut self.data).join("\n"),
                    if event.is_empty() {
                        "message".into()
                    } else {
                        event
                    },
                )
            });
        }
        let bytes = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&bytes);
        let (key, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match key {
            "data" => self.data.push(value.into()),
            "event" => self.event = value.into(),
            "id" if !value.contains('\0') => self.pending_id = Some(value.into()),
            "retry" if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                if let Ok(milliseconds) = value.parse() {
                    *retry = Duration::from_millis(milliseconds);
                }
            }
            _ => {}
        }
        None
    }
}
