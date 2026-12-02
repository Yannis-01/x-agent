//! Cordis service slot for the only tool-facing process creation seam.

use core_contracts::{
    SubprocessEnvironment, SubprocessError, SubprocessExecutor, SubprocessFuture, SubprocessHandle,
    SubprocessSpec,
};
use std::{ffi::OsStr, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub struct SubprocessExecutorService(Arc<dyn SubprocessExecutor>);

impl SubprocessExecutorService {
    pub fn new(backend: impl SubprocessExecutor) -> Self {
        Self(Arc::new(backend))
    }

    pub fn from_shared(backend: Arc<dyn SubprocessExecutor>) -> Self {
        Self(backend)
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
        self.0.resolve_executable(command, env)
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        spec.validate()?;
        self.0.spawn(spec)
    }
}
