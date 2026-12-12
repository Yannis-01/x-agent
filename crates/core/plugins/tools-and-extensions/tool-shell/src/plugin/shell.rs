//! Generation admission and logical call retirement over provider-owned ranges.
use crate::{LocalShellExecutor, ShellExecutorConfig, shell::ShellRunControl};
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use shell_contracts::{
    ShellError, ShellExecutor, ShellExecutorService, ShellFuture, ShellRequest, ShellStartFuture,
};
use std::{
    collections::BTreeMap,
    io,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};
use subprocess_contracts::SubprocessExecutorService;
use tokio::sync::Notify;

/// Trusted configuration for one published Shell generation. No product defaults.
#[derive(Clone, Debug)]
pub struct ShellExecutorPluginConfig {
    /// Interpreter selection and native termination grace for every call.
    pub shell: ShellExecutorConfig,
    /// Bounds active calls plus unobserved receipts retained after caller Drop.
    /// Admission reclaims abandoned receipts whose wait has succeeded already.
    /// A full generation rejects admission; it does not create a waiting task.
    pub max_in_flight: NonZeroUsize,
    /// Observation budget for logical calls and abandoned handle receipts.
    /// Expiry reports failure without shortening native termination grace.
    pub retirement_observation_timeout: Duration,
}

/// Publishes the existing Shell port over an injected Subprocess generation.
///
/// Retirement closes this generation permanently, cancels admitted calls, and
/// observes their logical completion. Caller Drop retains a bounded idempotent
/// process handle for retirement, without a detached Shell worker. A delivered
/// execution error completes the Shell frame; it is never proof of native
/// release and does not poison later Shell retirement. Actual process/IO owners
/// and final release diagnostics remain with the Subprocess provider/Host.
pub struct ShellExecutorPlugin;

impl Plugin for ShellExecutorPlugin {
    type Config = ShellExecutorPluginConfig;
    type Input = ShellExecutorPluginConfig;
    type PrepareError = ShellError;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ShellExecutorService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.shell.validate()?;
        if tokio::time::Instant::now()
            .checked_add(config.retirement_observation_timeout)
            .is_none()
        {
            return Err(ShellError::InvalidRequest {
                detail: "shell retirement observation timeout is not representable".into(),
            });
        }
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<SubprocessExecutorService>()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let subprocess = ctx
            .service_snapshot::<SubprocessExecutorService>()
            .map_err(io::Error::other)?;
        let backend = LocalShellExecutor::new((*subprocess).clone(), config.shell.clone())
            .map_err(io::Error::other)?
            .with_sandbox(ctx.context().clone());
        let scope = Arc::new(Scope {
            gate: Mutex::new(Gate {
                closed: false,
                next_id: 0,
                calls: BTreeMap::new(),
            }),
            changed: Notify::new(),
            limit: config.max_in_flight.get(),
        });
        let retiring = scope.clone();
        let timeout = config.retirement_observation_timeout;
        ctx.defer("shell calls", move || async move {
            retiring.retire(timeout).await
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(ShellExecutorService::new(ScopedShell {
            backend,
            scope,
            generation: ctx.cancellation(),
        })))
        .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ScopedShell {
    backend: LocalShellExecutor,
    scope: Arc<Scope>,
    generation: GenerationCancellation,
}

impl ShellExecutor for ScopedShell {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_> {
        Box::pin(async move {
            if self.generation.is_cancelled() {
                return Err(ShellError::Unavailable);
            }
            self.scope.reap_ready().await;
            let mut call = self.scope.admit(&self.generation)?;
            // Recheck the generation at the actual dispatch boundary. During
            // a native synchronous spawn, the shared stop token closes races.
            if self.generation.is_cancelled() {
                call.finish();
                return Err(ShellError::Unavailable);
            }
            let result = {
                let running = self.backend.run_scoped(request, &call.control);
                tokio::pin!(running);
                tokio::select! {
                    biased;
                    _ = self.generation.cancelled() => {
                        call.control.cancellation.cancel();
                        running.await
                    },
                    result = &mut running => result,
                }
            };
            call.finish();
            result
        })
    }

    fn start(&self, request: ShellRequest) -> ShellStartFuture<'_> {
        Box::pin(async move {
            // A detached process deliberately skips call admission: a `Call`
            // owns drop-cancellation and a generation-scoped record, while a
            // started process must outlive both. Its lifetime belongs to the
            // caller that holds the handle (a background job registry), which
            // is responsible for terminating it on shutdown.
            if self.generation.is_cancelled() {
                return Err(ShellError::Unavailable);
            }
            let started = self.backend.start(request).await?;
            if self.generation.is_cancelled() {
                let _ = started.terminate().await;
                return Err(ShellError::Unavailable);
            }
            Ok(started)
        })
    }
}

struct Scope {
    gate: Mutex<Gate>,
    changed: Notify,
    limit: usize,
}
struct Gate {
    closed: bool,
    next_id: u64,
    calls: BTreeMap<u64, Record>,
}
struct Record {
    control: Arc<ShellRunControl>,
    active: bool,
}
struct Call {
    scope: Arc<Scope>,
    id: u64,
    control: Arc<ShellRunControl>,
    finished: bool,
}

impl Scope {
    async fn reap_ready(&self) {
        let abandoned = self
            .gate
            .lock()
            .expect("shell admission poisoned")
            .calls
            .iter()
            .filter(|(_, call)| !call.active)
            .map(|(&id, call)| (id, call.control.clone()))
            .collect::<Vec<_>>();
        for (id, control) in abandoned {
            let process = control
                .process
                .lock()
                .expect("shell receipt poisoned")
                .clone();
            if let Some(process) = process {
                let mut waiting = process.wait();
                // One poll per bounded record, without waiting, workers or
                // treating a settled error as a resource-release receipt.
                let receipt =
                    std::future::poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx))).await;
                if matches!(receipt, Poll::Ready(Ok(_))) {
                    self.gate
                        .lock()
                        .expect("shell admission poisoned")
                        .calls
                        .remove(&id);
                    self.changed.notify_one();
                }
            }
        }
    }

    fn admit(self: &Arc<Self>, generation: &GenerationCancellation) -> Result<Call, ShellError> {
        let mut gate = self.gate.lock().expect("shell admission poisoned");
        if gate.closed || generation.is_cancelled() || gate.calls.len() >= self.limit {
            return Err(ShellError::Unavailable);
        }
        let id = gate.next_id;
        gate.next_id = id.checked_add(1).ok_or(ShellError::Unavailable)?;
        let control = Arc::new(ShellRunControl::new());
        gate.calls.insert(
            id,
            Record {
                control: control.clone(),
                active: true,
            },
        );
        Ok(Call {
            scope: self.clone(),
            id,
            control,
            finished: false,
        })
    }

    async fn retire(&self, timeout: Duration) -> io::Result<()> {
        {
            let mut gate = self.gate.lock().expect("shell admission poisoned");
            gate.closed = true;
            for call in gate.calls.values() {
                call.control.cancellation.cancel();
            }
        }
        let drain = async {
            let mut unconfirmed = 0_usize;
            let mut first = None;
            loop {
                let changed = self.changed.notified();
                let abandoned = {
                    let gate = self.gate.lock().expect("shell admission poisoned");
                    if gate.calls.is_empty() {
                        break;
                    }
                    gate.calls
                        .iter()
                        .find(|(_, call)| !call.active)
                        .map(|(&id, call)| (id, call.control.clone()))
                };
                if let Some((id, control)) = abandoned {
                    let process = control
                        .process
                        .lock()
                        .expect("shell receipt poisoned")
                        .clone();
                    if let Some(process) = process
                        && let Err(error) = process.wait().await
                    {
                        // A settled Err gives no native-release receipt.
                        // Report once, never loop over the immutable Err.
                        unconfirmed += 1;
                        first.get_or_insert_with(|| error.to_string());
                    }
                    self.gate
                        .lock()
                        .expect("shell admission poisoned")
                        .calls
                        .remove(&id);
                } else {
                    changed.await;
                }
            }
            if unconfirmed == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "{unconfirmed} abandoned shell receipts unconfirmed: {}",
                    first.unwrap_or_default()
                )))
            }
        };
        tokio::time::timeout(timeout, drain).await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "shell call retirement observation timed out; native ownership remains with the subprocess Host"))?
    }
}

impl Call {
    fn finish(&mut self) {
        self.scope
            .gate
            .lock()
            .expect("shell admission poisoned")
            .calls
            .remove(&self.id);
        self.finished = true;
        self.scope.changed.notify_one();
    }
}
impl Drop for Call {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.control.cancellation.cancel();
        let mut gate = self.scope.gate.lock().expect("shell admission poisoned");
        if self
            .control
            .process
            .lock()
            .expect("shell receipt poisoned")
            .is_some()
        {
            if let Some(record) = gate.calls.get_mut(&self.id) {
                record.active = false;
            }
        } else {
            gate.calls.remove(&self.id);
        }
        self.scope.changed.notify_one();
    }
}
