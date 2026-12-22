//! Local HTTP attempt observations; never propagate execution context to a model endpoint.

use agent_observation::{HttpClientObservation, headers};
use core_contracts::ErrorCategory;
use http::{HeaderMap, Method};

/// Strip propagation fields even if supplied by a codec, hook, or gateway configuration.
/// This is not a trust policy for arbitrary extension headers or protocol payloads.
pub fn strip_model_trace_headers(headers: &mut HeaderMap) {
    for name in [
        headers::TRACEPARENT,
        headers::TRACESTATE,
        "baggage",
        headers::JOURNEY_ID,
        headers::SSE_TRACE_CONTEXT,
    ] {
        headers.remove(name);
    }
}

pub enum HttpAttemptStage {
    Send,
    Response,
}

/// Own one physical attempt up to the response/decoder terminal or interruption.
/// The SDK labels an attempt dropped without a result as cancelled.
#[must_use]
pub struct ModelHttpAttempt(HttpClientObservation);

impl ModelHttpAttempt {
    pub fn start(method: &Method) -> Self {
        let method = match method.as_str() {
            "POST" => "POST",
            "GET" => "GET",
            "DELETE" => "DELETE",
            _ => "_OTHER",
        };
        Self(HttpClientObservation::start(
            "agent-core",
            "model.http",
            method,
        ))
    }

    pub fn headers(&mut self, status: u16) {
        self.0.response_status(status);
    }

    pub fn finish(self) {
        self.0.finish_response();
    }

    pub fn fail(self, stage: HttpAttemptStage, category: ErrorCategory) {
        match category {
            ErrorCategory::Cancelled => drop(self),
            ErrorCategory::Timeout => self.0.fail_with_outcome("timed_out", "model_timeout"),
            _ => self.0.fail(match stage {
                HttpAttemptStage::Send => "model_send",
                HttpAttemptStage::Response => "model_response",
            }),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/observation/http_attempt.rs"]
mod tests;
