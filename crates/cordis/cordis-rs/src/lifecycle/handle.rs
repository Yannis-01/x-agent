//! 应用侧控制句柄、交付与时代替换。

use super::{
    Command, Control, DisposeReport, Fiber, FiberId, FiberSnapshot, FiberState, LifecycleError,
    NEXT_FIBER, Reply, allocate, driver, invoking_fiber, invoking_fibers,
};
use crate::{
    Context,
    observation::ObservationKind,
    plugin::{Plugin, PluginPayload, PrepareUpdateError, PreparedChange, PreparedPlugin},
    wait_graph::{WaitEdge, WaitNode},
};
use std::{
    fmt,
    sync::{Arc, Mutex, RwLock},
};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Clone)]
pub struct FiberHandle(pub(super) Arc<Fiber>);

/// Internal admission metadata adapters run before apply, outside control locks.
#[cfg(feature = "loader")]
pub(crate) struct AdmissionCallback(pub(crate) Arc<dyn Fn(&FiberHandle) + Send + Sync>);

pub(crate) fn wait_for_fiber(target: FiberId) -> Result<WaitEdge, LifecycleError> {
    if invoking_fibers().contains(&target) {
        return Err(LifecycleError::RecursiveWait);
    }
    Ok(WaitEdge::enter(
        WaitNode::current(),
        WaitNode::Fiber(target),
    )?)
}

impl fmt::Debug for FiberHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("FiberHandle")
            .field(&self.state())
            .finish()
    }
}

impl FiberHandle {
    pub(crate) fn config_resources(&self) -> Result<crate::ResourceGroup, crate::ConfigError> {
        let epoch = {
            let control = self.0.control.lock().unwrap();
            if control.terminal {
                return Err(crate::ConfigError::Closing);
            }
            control.fiber_effects.clone()
        };
        crate::ResourceGroup::create(&epoch, "configuration resolution")
            .map_err(|_| crate::ConfigError::Closing)
    }
    /// Optional schema/definition supplied by the plugin author, never inferred
    /// from Rust's erased input. Metadata is read-only and grants no authority.
    pub fn config_metadata(&self) -> Option<crate::ConfigValue> {
        self.0
            .control
            .lock()
            .unwrap()
            .payload
            .as_ref()?
            .config_metadata
            .clone()
    }
    /// Inspect the committed effective input without knowing its plugin type.
    /// Projections are snapshots; the underlying Arc retains exact identity.
    pub fn effective_config(&self) -> Result<crate::ConfigValue, crate::ConfigError> {
        let payload = self
            .0
            .control
            .lock()
            .unwrap()
            .payload
            .clone()
            .ok_or(crate::ConfigError::Closing)?;
        payload.current_value()
    }
    /// Resolve raw input through the target's codec and the current middleware
    /// snapshot. Preview does not commit or acquire target-owned effects.
    pub fn resolve_config(
        &self,
        raw: crate::ConfigValue,
    ) -> Result<crate::ConfigValue, crate::ConfigError> {
        let payload = {
            let control = self.0.control.lock().unwrap();
            if control.terminal {
                return Err(crate::ConfigError::Closing);
            }
            control.payload.clone().ok_or(crate::ConfigError::Closing)?
        };
        let mut resolved =
            crate::configuration::resolve(self, &payload, crate::ConfigPhase::Preview, Some(raw))?;
        payload.inspect_value(resolved.take_value()?.value.clone())
    }
    #[cfg(feature = "loader")]
    pub(crate) fn downgrade(&self) -> std::sync::Weak<Fiber> {
        Arc::downgrade(&self.0)
    }
    pub(crate) fn from_fiber(fiber: Arc<Fiber>) -> Self {
        Self(fiber)
    }

    pub(crate) fn request_stop(&self) {
        self.0.request_stop();
    }
    /// Request termination now; `dispose().await` confirms cleanup completion.
    pub fn request_dispose(&self) {
        self.0.request_stop();
    }
    /// Withdraw admission, drain leased calls, then cancel background resources.
    pub fn request_retire(&self) {
        self.0.request_retire();
    }
    pub async fn retire(&self) -> Result<DisposeReport, LifecycleError> {
        let wait = wait_for_fiber(self.id())?;
        self.0.request_retire();
        wait.until(self.0.wait_disposed()).await?
    }
    pub fn dispose_report(&self) -> Option<DisposeReport> {
        match &*self.0.disposed.borrow() {
            Some(super::TerminalOutcome::Disposed(report)) => Some(report.clone()),
            _ => None,
        }
    }
    pub(crate) async fn wait_disposed(&self) -> Result<DisposeReport, LifecycleError> {
        self.0.wait_disposed().await
    }

    pub fn context(&self) -> Context {
        self.0
            .control
            .lock()
            .unwrap()
            .live_context
            .clone()
            .unwrap_or_else(|| {
                let mut context = self.0.context.clone();
                context.access = None;
                context
            })
    }

    pub fn parent_context(&self) -> Context {
        self.0.parent.clone()
    }

    pub fn get_effects(&self) -> Vec<crate::EffectMeta> {
        let control = self.0.control.lock().unwrap();
        let mut effects = control
            .generation
            .as_ref()
            .map(|generation| generation.effects())
            .unwrap_or_default();
        effects.extend(control.fiber_effects.effects());
        effects
    }

    pub fn id(&self) -> FiberId {
        self.0.id()
    }

    /// Stable definition identity, including after this instance has stopped.
    /// This is process-local metadata, not a persisted package identifier.
    pub fn plugin_identity(&self) -> crate::PluginIdentity {
        self.0.plugin_identity()
    }

    pub fn state(&self) -> FiberSnapshot {
        self.0.snapshot()
    }

    /// Snapshot the committed dependency declaration without rerunning Plugin::inject.
    /// Available during apply, Pending and Failed; None after the payload is retired.
    /// A prepared or vetoed update never changes this view before commit.
    pub fn inject(&self) -> Option<Vec<crate::DependencyInfo>> {
        self.0
            .control
            .lock()
            .unwrap()
            .payload
            .as_ref()
            .map(|payload| payload.dependencies().entries())
    }

    /// Await startup and reject configuration/application failures, as TS await.
    pub async fn ready(&self) -> Result<FiberSnapshot, LifecycleError> {
        let snapshot = self.settle().await?;
        if let Some(failure) = &snapshot.failure {
            return Err(LifecycleError::ActivationFailed(failure.clone()));
        }
        Ok(snapshot)
    }

    pub async fn settle(&self) -> Result<FiberSnapshot, LifecycleError> {
        wait_for_fiber(self.id())?
            .until(async {
                match self.submit(Command::Ready).await {
                    Err(LifecycleError::Closing) => self
                        .0
                        .wait_disposed()
                        .await
                        .map(|report| report.final_snapshot),
                    result => result,
                }
            })
            .await?
    }

    pub async fn wait_state(&self, after_revision: u64) -> Result<FiberSnapshot, LifecycleError> {
        wait_for_fiber(self.id())?
            .until(self.0.observe_state(|state| {
                state.revision > after_revision || state.state == FiberState::Disposed
            }))
            .await?
    }

    pub async fn restart(&self) -> Result<FiberSnapshot, LifecycleError> {
        wait_for_fiber(self.id())?
            .until(self.submit(Command::Restart))
            .await?
    }

    pub fn prepare_update<P: Plugin>(
        &self,
        config: P::Config,
    ) -> Result<PreparedChange<P>, PrepareUpdateError<P>> {
        let (revision, payload) = {
            let control = self.0.control.lock().unwrap();
            if control.terminal {
                return Err(PrepareUpdateError::<P>::Closing);
            }
            (
                control.config_revision,
                control
                    .payload
                    .clone()
                    .ok_or(PrepareUpdateError::<P>::Closing)?,
            )
        };
        payload.prepare_change::<P>(self.id(), revision, config)
    }

    /// Prepare and start an update now; dropping the wait does not cancel it.
    pub fn update<P: Plugin>(
        &self,
        config: P::Config,
    ) -> impl std::future::Future<
        Output = Result<super::UpdateOutcome, super::ConfigUpdateError<P::PrepareError>>,
    >
    + Send
    + 'static
    + use<P> {
        let change = self.prepare_update::<P>(config);
        let fiber = self.clone();
        let call = crate::execution::start(&self.0.parent.inner().microtasks, async move {
            fiber.update_prepared(change?).await.map_err(Into::into)
        });
        async move {
            call.await
                .map_err(|_| super::UpdateError::OutcomeUnknown(LifecycleError::DriverStopped))?
        }
    }

    /// Commit an explicitly reviewed candidate, retaining its base revision.
    pub async fn update_prepared<P: Plugin>(
        &self,
        change: PreparedChange<P>,
    ) -> Result<super::UpdateOutcome, super::UpdateError> {
        let wait = wait_for_fiber(self.id())?;
        if change.fiber_id != self.id() {
            return Err(LifecycleError::StaleChange.into());
        }
        if self.0.is_stopping() {
            return Err(self.driver_error().into());
        }
        let (reply, response) = oneshot::channel();
        self.0
            .commands
            .send(Command::Update {
                base_revision: change.config_revision,
                payload: change.payload,
                reply,
            })
            .map_err(|_| super::UpdateError::NotCommitted(self.driver_error()))?;
        wait.until(response)
            .await
            .map_err(|_| super::UpdateError::OutcomeUnknown(LifecycleError::RecursiveWait))?
            .map_err(|_| super::UpdateError::OutcomeUnknown(self.driver_error()))?
    }

    pub async fn replace_instance<P: Plugin>(
        &self,
        prepared: PreparedPlugin<P>,
    ) -> Result<FiberHandle, LifecycleError> {
        let wait = wait_for_fiber(self.id())?;
        let owner = {
            self.0
                .context
                .inner()
                .owned_plugins
                .lock()
                .expect("plugin ownership")
                .owner(self.id())
        };
        let owner = owner
            .map(|owner| owner.scope())
            .transpose()
            .map_err(|_| LifecycleError::Closing)?;
        let old = self.0.clone();
        let (mut reply, response) = oneshot::channel();
        if !old.request_stop() {
            return Err(LifecycleError::Closing);
        }
        let executor = old.context.inner().executor.clone();
        executor.spawn(crate::execution::inherit_owners(
            invoking_fibers(),
            async move {
                let result = async {
                    old.wait_disposed().await?;
                    if reply.is_closed() {
                        return Err(LifecycleError::Closing);
                    }
                    tokio::select! {
                        biased;
                        _ = reply.closed() => Err(LifecycleError::Closing),
                        result = async {
                            match owner {
                                Some(owner) => {
                                    let (pending, _) = wait_for_adoption_with(&old.parent, prepared.payload, move |child| {
                                        owner.register_owned_child(child).map(drop)
                                    }).await?;
                                    Ok(pending)
                                }
                                None => wait_for_adoption(&old.parent, prepared.payload).await,
                            }
                        } => result,
                    }
                }
                .await;
                // 接收方在旧代次终止后仍可取消，新实例由未交付凭据负责回收。
                let _ = reply.send(result);
            },
        ));
        let pending = wait
            .until(response)
            .await?
            .map_err(|_| LifecycleError::DriverStopped)??;
        Ok(pending.adopt())
    }

    pub async fn dispose(&self) -> Result<DisposeReport, LifecycleError> {
        let wait = wait_for_fiber(self.id())?;
        self.0.request_stop();
        wait.until(self.0.wait_disposed()).await?
    }

    async fn submit(
        &self,
        build: impl FnOnce(Reply) -> Command,
    ) -> Result<FiberSnapshot, LifecycleError> {
        let (send, receive) = oneshot::channel();
        if self.0.is_stopping() {
            return Err(self.driver_error());
        }
        self.0
            .commands
            .send(build(send))
            .map_err(|_| self.driver_error())?;
        receive.await.map_err(|_| self.driver_error())?
    }

    fn driver_error(&self) -> LifecycleError {
        if self.0.driver_stopped() {
            LifecycleError::DriverStopped
        } else if self.0.is_stopping() {
            LifecycleError::Closing
        } else {
            LifecycleError::DriverStopped
        }
    }
}

impl Context {
    pub async fn spawn<P: Plugin>(
        &self,
        prepared: PreparedPlugin<P>,
    ) -> Result<FiberHandle, LifecycleError> {
        let mut context = self.clone();
        context.access = None;
        let pending = wait_for_adoption(&context, prepared.payload).await?;
        Ok(pending.adopt())
    }

    pub(crate) async fn spawn_child<P: Plugin, T: Send>(
        &self,
        prepared: PreparedPlugin<P>,
        on_admit: impl FnOnce(FiberHandle) -> Result<T, crate::GenerationClosed> + Send,
    ) -> Result<T, LifecycleError> {
        let (pending, result) = wait_for_adoption_with(self, prepared.payload, on_admit).await?;
        pending.adopt();
        Ok(result)
    }
}

pub(crate) struct PendingAdoption(pub(crate) Option<FiberHandle>);

impl PendingAdoption {
    pub(crate) fn adopt(mut self) -> FiberHandle {
        self.0.take().expect("句柄交付只能执行一次")
    }
}

impl Drop for PendingAdoption {
    fn drop(&mut self) {
        if let Some(fiber) = &self.0 {
            fiber.request_dispose();
        }
    }
}

async fn wait_for_adoption(
    parent: &Context,
    payload: PluginPayload,
) -> Result<PendingAdoption, LifecycleError> {
    wait_for_adoption_with(parent, payload, |_| Ok(()))
        .await
        .map(|(pending, ())| pending)
}

async fn wait_for_adoption_with<T: Send>(
    parent: &Context,
    payload: PluginPayload,
    on_admit: impl FnOnce(FiberHandle) -> Result<T, crate::GenerationClosed> + Send,
) -> Result<(PendingAdoption, T), LifecycleError> {
    let id = FiberId(allocate(&NEXT_FIBER));
    let context = parent
        .try_with_child_event_scope()
        .map_err(LifecycleError::EventScope)?
        .for_fiber(id);
    let wait = wait_for_fiber(id)?;
    let initial = FiberSnapshot {
        fiber_id: id,
        plugin_name: payload.name().clone(),
        spawn_origin: invoking_fiber(),
        state: FiberState::Loading,
        revision: 1,
        config_revision: 1,
        generation_id: None,
        missing_dependencies: Vec::new(),
        failure: None,
    };
    let (send, receive) = mpsc::unbounded_channel();
    let fiber = Arc::new(Fiber {
        id,
        plugin_identity: payload.identity(),
        parent: parent.clone(),
        context,
        control: Mutex::new(Control {
            config_revision: initial.config_revision,
            payload: Some(payload),
            generation: None,
            fiber_effects: crate::effect::Generation::new(
                parent.inner().executor.clone(),
                Some(id),
            ),
            live_context: None,
            terminal: false,
            cancel_on_stop: false,
        }),
        state: RwLock::new(initial.clone()),
        revisions: watch::Sender::new(initial.revision),
        stop: watch::Sender::new(false),
        disposed: watch::Sender::new(None),
        commands: send,
    });

    let pending = PendingAdoption(Some(FiberHandle(fiber.clone())));
    #[cfg(feature = "loader")]
    if let Some(callback) = fiber.context.extension::<AdmissionCallback>() {
        (callback.0)(&FiberHandle::from_fiber(fiber.clone()));
    }
    let runtime = parent.inner();
    runtime.registry.admit(fiber.clone());
    runtime
        .observations
        .publish(ObservationKind::FiberAdmitted {
            fiber_id: id,
            plugin_name: initial.plugin_name,
        });
    fiber.notify_plugin(crate::PluginChangeKind::Added);
    let admitted = on_admit(FiberHandle(fiber.clone()));
    if admitted.is_err() {
        fiber.request_stop();
    }
    runtime.executor.spawn(driver::run(fiber.clone(), receive));
    let admitted = admitted.map_err(|_| LifecycleError::Closing)?;

    // 交付入口始终持有 PendingAdoption。等待被取消时，终止仍由仲裁器推进。
    let state = wait
        .until(fiber.observe_state(|state| {
            matches!(
                state.state,
                FiberState::Active
                    | FiberState::Pending
                    | FiberState::Failed
                    | FiberState::Disposed
            )
        }))
        .await??;
    if state.state == FiberState::Disposed {
        return Err(LifecycleError::Closing);
    }
    Ok((pending, admitted))
}
