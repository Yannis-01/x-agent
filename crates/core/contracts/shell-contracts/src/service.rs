//! Cordis service slot for shell semantics over SubprocessExecutor.

use crate::{ShellError, ShellExecutor, ShellFuture, ShellRequest, ShellStartFuture};
use std::sync::Arc;

#[derive(Clone)]
pub struct ShellExecutorService(Arc<dyn ShellExecutor>);

impl ShellExecutorService {
    pub fn new(backend: impl ShellExecutor) -> Self {
        Self(Arc::new(backend))
    }

    pub fn from_shared(backend: Arc<dyn ShellExecutor>) -> Self {
        Self(backend)
    }
}

impl cordis_rs::Service for ShellExecutorService {
    const NAME: &'static str = "codeagent.shell.executor";
}

impl ShellExecutor for ShellExecutorService {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_> {
        if let Err(error) = request.validate() {
            return Box::pin(async move { Err(error) });
        }
        if request.cancellation.is_cancelled() {
            return Box::pin(async { Err(ShellError::Cancelled) });
        }
        self.0.execute(request)
    }

    fn start(&self, request: ShellRequest) -> ShellStartFuture<'_> {
        if let Err(error) = request.validate() {
            return Box::pin(async move { Err(error) });
        }
        if request.cancellation.is_cancelled() {
            return Box::pin(async { Err(ShellError::Cancelled) });
        }
        self.0.start(request)
    }
}
