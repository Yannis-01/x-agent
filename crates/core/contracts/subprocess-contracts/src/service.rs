//! Cordis service slot for the only tool-facing process creation seam.

use std::{ffi::OsStr, path::PathBuf, sync::Arc};

use crate::{
    StreamingFuture, StreamingProcess, StreamingProcessError, StreamingProcessLauncher,
    StreamingProcessSpec, SubprocessEnvironment, SubprocessError, SubprocessExecutor,
    SubprocessFuture, SubprocessHandle, SubprocessSpec,
};

#[derive(Clone)]
pub struct SubprocessExecutorService {
    executor: Arc<dyn SubprocessExecutor>,
    streaming: Option<Arc<dyn StreamingProcessLauncher>>,
}

impl SubprocessExecutorService {
    pub fn new(backend: impl SubprocessExecutor) -> Self {
        Self {
            executor: Arc::new(backend),
            streaming: None,
        }
    }

    pub fn from_shared(backend: Arc<dyn SubprocessExecutor>) -> Self {
        Self {
            executor: backend,
            streaming: None,
        }
    }

    /// Attach the long-lived streaming process provider of the same runtime.
    pub fn with_streaming(mut self, streaming: Arc<dyn StreamingProcessLauncher>) -> Self {
        self.streaming = Some(streaming);
        self
    }
}

impl cordis_rs::Service for SubprocessExecutorService {
    const NAME: &'static str = "codeagent.process.subprocess";
}

impl SubprocessExecutor for SubprocessExecutorService {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        self.executor.resolve_executable(command, env)
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        spec.validate()?;
        self.executor.spawn(spec)
    }
}

impl StreamingProcessLauncher for SubprocessExecutorService {
    fn start(&self, spec: StreamingProcessSpec) -> StreamingFuture<'_, Box<dyn StreamingProcess>> {
        match &self.streaming {
            Some(streaming) => streaming.start(spec),
            None => Box::pin(async { Err(StreamingProcessError::Unavailable) }),
        }
    }
}
