//! Cordis service for per-session model request recording.
use crate::request_log::{RequestInfo, WrapStream};
use cordis_rs::Service;

type Recorder = dyn Fn(RequestInfo<'_>) -> Option<WrapStream> + Send + Sync;

/// Optional model-domain service. The implementation owns storage and lifecycle.
pub struct RequestLog(Box<Recorder>);

impl Service for RequestLog {
    const NAME: &'static str = "codeagent.model.llm-request";
}

impl RequestLog {
    pub fn new(
        recorder: impl Fn(RequestInfo<'_>) -> Option<WrapStream> + Send + Sync + 'static,
    ) -> Self {
        Self(Box::new(recorder))
    }

    /// Return None when recording is disabled or the session is not persistent.
    pub fn for_call(&self, info: RequestInfo<'_>) -> Option<WrapStream> {
        (self.0)(info)
    }
}
