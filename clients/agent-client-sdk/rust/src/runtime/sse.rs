use super::{Client, PreparedRequest, SdkError};
use futures_util::Stream;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use std::{pin::Pin, time::Duration};
pub use tokio_util::sync::CancellationToken;

/// Known events use generated types. Unrecognized JSON and text are preserved.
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
    /// Maximum reconnects after the first connection. None retries indefinitely.
    pub max_retries: Option<u32>,
    pub cancellation: Option<CancellationToken>,
}

impl Default for SseOptions {
    fn default() -> Self {
        Self {
            initial_retry: Duration::from_secs(3),
            max_retry_delay: Duration::from_secs(30),
            max_retries: None,
            cancellation: None,
        }
    }
}

impl Client {
    pub(crate) async fn sse<T: DeserializeOwned + Send + 'static>(
        &self,
        request: PreparedRequest,
        options: SseOptions,
    ) -> Result<EventStream<T>, SdkError> {
        let client = self.clone();
        let cancellation = options.cancellation.unwrap_or_default();
        Ok(Box::pin(async_stream::stream! {
            use futures_util::StreamExt;

            let mut last_id = None;
            let mut initial_retry = options.initial_retry;
            let mut attempts = 0_u32;
            loop {
                let response = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return,
                    response = client.send(&request, last_id.as_deref()) => response,
                };
                if let Ok(response) = response {
                    let mut body = response.into_data_stream();
                    let mut parser = Frames::default();
                    loop {
                        let frame = tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => return,
                            frame = body.next() => frame,
                        };
                        let Some(Ok(chunk)) = frame else { break };
                        for byte in chunk {
                            if parser.after_cr {
                                parser.after_cr = false;
                                if byte == b'\n' {
                                    continue;
                                }
                            }
                            match byte {
                                b'\r' | b'\n' => {
                                    parser.after_cr = byte == b'\r';
                                    if let Some(data) = parser.end_line(&mut last_id, &mut initial_retry) {
                                        if cancellation.is_cancelled() {
                                            return;
                                        }
                                        let event = match serde_json::from_str(&data) {
                                            Ok(event) => EventData::Known(event),
                                            Err(_) => match serde_json::from_str(&data) {
                                                Ok(value) => EventData::Json(value),
                                                Err(_) => EventData::Raw(data),
                                            },
                                        };
                                        yield Ok(event);
                                    }
                                }
                                _ => parser.line.push(byte),
                            }
                        }
                    }
                }

                if options.max_retries.is_some_and(|max| attempts >= max) {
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
    line: Vec<u8>,
    data: Vec<String>,
    after_cr: bool,
    pending_id: Option<String>,
}

impl Frames {
    fn end_line(&mut self, last_id: &mut Option<String>, retry: &mut Duration) -> Option<String> {
        if self.line.is_empty() {
            if let Some(id) = self.pending_id.take() {
                *last_id = Some(id);
            }
            return (!self.data.is_empty()).then(|| std::mem::take(&mut self.data).join("\n"));
        }
        let bytes = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&bytes);
        let (key, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match key {
            "data" => self.data.push(value.into()),
            "id" if !value.contains('\0') => self.pending_id = Some(value.into()),
            "retry" if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
                if let Ok(ms) = value.parse() {
                    *retry = Duration::from_millis(ms);
                }
            }
            _ => {}
        }
        None
    }
}
