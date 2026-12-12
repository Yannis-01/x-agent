//! Bounded OTLP/HTTP batches. Retry the identical bytes only for transient errors.
use crate::{Config, LOG_TARGET, diagnostics::Diagnostics, wire::encode};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse;
use prost::Message;
use reqwest::{
    Client, Response,
    header::{CONTENT_TYPE, RETRY_AFTER},
};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout_at};

const BATCH: usize = 64;
const INTERVAL: Duration = Duration::from_secs(1);
const TIMEOUT: Duration = Duration::from_secs(3);
const RETRIES: u32 = 2;

pub(crate) fn client(config: &Config) -> Result<Client, reqwest::Error> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(TIMEOUT);
    for root in &config.roots {
        builder = builder.add_root_certificate(root.clone());
    }
    builder.build()
}

pub(crate) async fn send(
    client: Client,
    config: Config,
    mut rx: crate::queue::Queues,
    stats: &Diagnostics,
) {
    let mut unavailable = false;
    let mut cooldown = None;
    while let Some(first) = rx.recv().await {
        if let Some(until) = cooldown.take() {
            tokio::time::sleep_until(until).await;
        }
        let deadline = Instant::now() + INTERVAL;
        let mut batch = Vec::with_capacity(BATCH);
        batch.push(first);
        while batch.len() < BATCH {
            match timeout_at(deadline, rx.recv()).await {
                Ok(Some(span)) => batch.push(span),
                _ => break,
            }
        }
        let count = batch.len();
        match upload(&client, &config, encode(batch)).await {
            Err(failure) => {
                if failure.reason == "partial_success" {
                    stats.partial_batches.inc();
                } else {
                    stats.failed_batches.inc();
                }
                cooldown = failure.retry_after.map(|delay| Instant::now() + delay);
                if !unavailable {
                    unavailable = true;
                    tracing::warn!(target: LOG_TARGET, count, status = failure.status, reason = failure.reason,
                        "OTel trace export incomplete");
                }
            }
            Ok(()) if unavailable => {
                unavailable = false;
                tracing::info!(target: LOG_TARGET, "OTel trace export recovered");
            }
            _ => {}
        }
    }
}

#[derive(Debug)]
struct Failure {
    status: u16,
    reason: &'static str,
    retry_after: Option<Duration>,
}

async fn upload(client: &Client, config: &Config, body: Vec<u8>) -> Result<(), Failure> {
    for attempt in 0..=RETRIES {
        let result = client
            .post(config.endpoint.clone())
            .headers(config.headers.clone())
            .header(CONTENT_TYPE, "application/x-protobuf")
            .body(body.clone())
            .send()
            .await;
        let failure = match result {
            Ok(response) if response.status().is_success() => return accepted(response).await,
            Ok(response) => {
                let status = response.status().as_u16();
                let mut failure = Failure {
                    status,
                    reason: "http",
                    retry_after: None,
                };
                if !matches!(status, 429 | 502 | 503 | 504) {
                    return Err(failure);
                }
                failure.retry_after = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| retry_after(v.to_str().ok()?, std::time::SystemTime::now()));
                failure
            }
            Err(error) => {
                let failure = Failure {
                    status: 0,
                    reason: "transport",
                    retry_after: None,
                };
                if !error.is_timeout() && !error.is_connect() && !error.is_request() {
                    return Err(failure);
                }
                failure
            }
        };
        let delay = failure.retry_after;
        if attempt == RETRIES || delay.is_some_and(|delay| delay > TIMEOUT) {
            return Err(failure);
        }
        let backoff = Duration::from_millis((200 << attempt) + rand::random_range(0..100));
        sleep(delay.unwrap_or(backoff)).await;
    }
    unreachable!("last attempt always returns")
}

fn retry_after(value: &str, now: std::time::SystemTime) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u32>() {
        return Some(Duration::from_secs(seconds.into()));
    }
    Some(
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(now)
            .unwrap_or_default(),
    )
}

// Never retry partial success: a second copy would duplicate the accepted spans.
// Do not retain an unbounded proxy error page or log the server-provided message.
async fn accepted(mut response: Response) -> Result<(), Failure> {
    let status = response.status().as_u16();
    let invalid = || Failure {
        status,
        reason: "invalid_ack",
        retry_after: None,
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        if bytes.len() + chunk.len() > 65536 {
            return Err(invalid());
        }
        bytes.extend_from_slice(&chunk);
    }
    let json = response
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"application/json"));
    let rejected = if !bytes.is_empty() && (json || bytes.first() == Some(&b'{')) {
        json_rejected(&bytes).ok_or_else(invalid)?
    } else {
        let ack = ExportTraceServiceResponse::decode(bytes.as_slice()).map_err(|_| invalid())?;
        ack.partial_success.is_some_and(|p| p.rejected_spans != 0)
    };
    if rejected {
        return Err(Failure {
            status,
            reason: "partial_success",
            retry_after: None,
        });
    }
    Ok(())
}

// Some gateways return batch results or an asynchronous queue receipt instead
// of an OTLP response. Never log the returned payload.
fn json_rejected(bytes: &[u8]) -> Option<bool> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let object = value.as_object()?;
    if object.is_empty() {
        return Some(false);
    }
    if object.contains_key("error") || object.get("success").is_some_and(|s| s != true) {
        return None;
    }
    if let Some(errors) = object.get("errors") {
        let successes = object.get("successes")?.as_array()?;
        let mut rejected = !errors.as_array()?.is_empty();
        for item in successes {
            let status = item.get("status")?.as_u64()?;
            rejected |= !(200..300).contains(&status);
        }
        return Some(rejected);
    }
    if let Some(partial) = object.get("partialSuccess") {
        return match partial.as_object()?.get("rejectedSpans") {
            None => Some(false),
            Some(n) => n
                .as_u64()
                .or_else(|| n.as_str()?.parse().ok())
                .map(|n| n != 0),
        };
    }
    (!object.get("name")?.as_str()?.is_empty()
        && !object.get("id")?.as_str()?.is_empty()
        && object.get("data")?.is_object())
    .then_some(false)
}

#[cfg(test)]
#[path = "../tests/unit/export.rs"]
mod tests;
