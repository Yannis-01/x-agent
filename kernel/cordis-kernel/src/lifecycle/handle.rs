//! 应用侧控制句柄、交付与时代替换。

use super::{
    Command, Control, DisposeReport, Fiber, FiberId, FiberSnapshot, FiberState, LifecycleError,
    NEXT_FIBER, OWNERS, Reply, allocate, driver, invoking_fiber, invoking_fibers,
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
pub struct FiberHandle(Arc<Fiber>);

fn wait_for_fiber(target: FiberId) -> Result<WaitEdge, LifecycleError> {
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
    pub fn id(&self) -> FiberId {
        self.0.id()
    }

    pub fn state(&self) -> FiberSnapshot {
        self.0.snapshot()
    }

    pub async fn ready(&self) -> Result<FiberSnapshot, LifecycleError> {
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

    pub async fn update<P: Plugin>(
        &self,
        change: PreparedChange<P>,
    ) -> Result<FiberSnapshot, LifecycleError> {
        let wait = wait_for_fiber(self.id())?;
        if change.fiber_id != self.id() {
            return Err(LifecycleError::StaleChange);
        }
        wait.until(self.submit(|reply| Command::Update {
            base_revision: change.config_revision,
            payload: change.payload,
            reply,
        }))
        .await?
    }

    pub async fn era_swap<P: Plugin>(
        &self,
        prepared: PreparedPlugin<P>,
    ) -> Result<FiberHandle, LifecycleError> {
        let wait = wait_for_fiber(self.id())?;
        let old = self.0.clone();
        let (mut reply, response) = oneshot::channel();
        if !old.request_stop() {
            return Err(LifecycleError::Closing);
        }
        let executor = old.context.inner().executor.clone();
        executor.spawn(OWNERS.scope(invoking_fibers(), async move {
            let result = async {
                old.wait_disposed().await?;
                if reply.is_closed() {
                    return Err(LifecycleError::Closing);
                }
                tokio::select! {
                    biased;
                    _ = reply.closed() => Err(LifecycleError::Closing),
                    result = wait_for_adoption(&old.parent, prepared.payload) => result,
                }
            }
            .await;
            // 接收方在旧代次终止后仍可取消，新实例由未交付凭据负责回收。
            let _ = reply.send(result);
        }));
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
        let pending = wait_for_adoption(self, prepared.payload).await?;
        Ok(pending.adopt())
    }
}

struct PendingAdoption(Option<Arc<Fiber>>);

impl PendingAdoption {
    fn adopt(mut self) -> FiberHandle {
        FiberHandle(self.0.take().expect("句柄交付只能执行一次"))
    }
}

impl Drop for PendingAdoption {
    fn drop(&mut self) {
        if let Some(fiber) = &self.0 {
            fiber.request_stop();
        }
    }
}

async fn wait_for_adoption(
    parent: &Context,
    payload: PluginPayload,
) -> Result<PendingAdoption, LifecycleError> {
    let context = parent.fresh_scope().map_err(LifecycleError::Scope)?;
    let id = FiberId(allocate(&NEXT_FIBER));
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
        parent: parent.clone(),
        context,
        control: Mutex::new(Control {
            config_revision: initial.config_revision,
            payload: Some(payload),
            generation: None,
            terminal: false,
        }),
        state: RwLock::new(initial.clone()),
        revisions: watch::Sender::new(initial.revision),
        stop: watch::Sender::new(false),
        disposed: watch::Sender::new(None),
        commands: send,
    });

    let pending = PendingAdoption(Some(fiber.clone()));
    let runtime = parent.inner();
    runtime.registry.admit(fiber.clone());
    runtime
        .observations
        .publish(ObservationKind::FiberAdmitted {
            fiber_id: id,
            plugin_name: initial.plugin_name,
        });
    runtime.executor.spawn(driver::run(fiber.clone(), receive));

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
    Ok(pending)
}
