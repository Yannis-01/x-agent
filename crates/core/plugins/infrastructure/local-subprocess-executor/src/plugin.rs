//! Generation admission; actual OS ownership and bounded capacity belong to Host.
use crate::{LocalStreamingProcessLauncher, LocalSubprocessExecutor};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use subprocess_contracts::{
    StreamingFuture, StreamingProcess, StreamingProcessError, StreamingProcessLauncher,
    StreamingProcessSpec, SubprocessEnvironment, SubprocessError, SubprocessExecutor,
    SubprocessExecutorService, SubprocessFuture, SubprocessHandle, SubprocessSpec,
};

/// One generation's admission and receipts; it never owns native resources.
pub(crate) struct ScopeGate {
    pub(crate) closed: AtomicBool,
    pub(crate) resolving: AtomicUsize,
    pub(crate) ids: Mutex<BTreeSet<u64>>,
    pub(crate) failures: Mutex<(u64, Option<String>)>,
}
impl ScopeGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            closed: AtomicBool::new(false),
            resolving: AtomicUsize::new(0),
            ids: Mutex::new(BTreeSet::new()),
            failures: Mutex::new((0, None)),
        })
    }
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
    pub(crate) fn failed(&self, detail: &str) {
        let mut failures = self.failures.lock().expect("scope failures poisoned");
        failures.0 = failures.0.saturating_add(1);
        if failures.1.is_none() {
            failures.1 = Some(detail.to_owned());
        }
    }
}

pub struct LocalSubprocessExecutorPlugin;
impl Plugin for LocalSubprocessExecutorPlugin {
    type Config = LocalSubprocessExecutor;
    type Input = LocalSubprocessExecutor;
    type PrepareError = SubprocessError;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        SubprocessExecutorService::NAME
    }
    fn prepare(&self, view: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        view.check_available()?;
        Ok(view)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, view: &Self::Input) -> Result<(), io::Error> {
        let scope = ScopeGate::new();
        let retiring_scope = scope.clone();
        let retiring_view = view.clone();
        let generation = ctx.cancellation();
        ctx.defer("effect", move || async move {
            retiring_scope.close();
            retiring_view.retire_scope(&retiring_scope).await
        })
        .map_err(io::Error::other)?;
        let service = SubprocessExecutorService::new(ScopedView {
            view: view.clone(),
            scope: scope.clone(),
            generation: generation.clone(),
        })
        .with_streaming(Arc::new(ScopedStreaming {
            inner: LocalStreamingProcessLauncher,
            scope,
            generation,
        }));
        ctx.provide(Arc::new(service)).map_err(io::Error::other)?;
        Ok(())
    }
}

struct ScopedStreaming {
    inner: LocalStreamingProcessLauncher,
    scope: Arc<ScopeGate>,
    generation: GenerationCancellation,
}
impl StreamingProcessLauncher for ScopedStreaming {
    fn start(&self, spec: StreamingProcessSpec) -> StreamingFuture<'_, Box<dyn StreamingProcess>> {
        if self.generation.is_cancelled() || self.scope.closed.load(Ordering::Acquire) {
            return Box::pin(async { Err(StreamingProcessError::Unavailable) });
        }
        self.inner.start(spec)
    }
}
struct ScopedView {
    view: LocalSubprocessExecutor,
    scope: Arc<ScopeGate>,
    generation: GenerationCancellation,
}
struct ResolutionPermit(Arc<ScopeGate>);
impl Drop for ResolutionPermit {
    fn drop(&mut self) {
        self.0.resolving.fetch_sub(1, Ordering::AcqRel);
    }
}
impl ScopedView {
    fn available(&self) -> Result<(), SubprocessError> {
        if self.generation.is_cancelled() || self.scope.closed.load(Ordering::Acquire) {
            Err(SubprocessError::Unavailable)
        } else {
            Ok(())
        }
    }
}
impl SubprocessExecutor for ScopedView {
    fn resolve_executable<'a>(
        &'a self,
        command: &'a OsStr,
        env: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, PathBuf> {
        Box::pin(async move {
            self.available()?;
            self.scope.resolving.fetch_add(1, Ordering::AcqRel);
            let _permit = ResolutionPermit(self.scope.clone());
            self.available()?;
            self.view.resolve_executable(command, env).await
        })
    }
    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        self.available()?;
        self.view.spawn_scoped(spec, Some(self.scope.clone()))
    }
}
mod factory;
pub use factory::{Activation, Factory};
