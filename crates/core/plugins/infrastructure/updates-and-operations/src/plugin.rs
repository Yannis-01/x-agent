//! 人工维护控制器随原生代次发布和退役。

use crate::coordinator::ManagedControl;
use agent_runtime_contracts::maintenance::{
    OperatorMaintenanceAction as Action, OperatorMaintenanceState as State,
};
use context_management_contracts::services::SnapshotCaptureService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::maintenance::{
    MaintenanceCommand as Command, MaintenanceConfig as ControlConfig,
    MaintenanceControl as Control, MaintenanceControlBackend, MaintenanceFailure as Failure,
    MaintenancePermit, MaintenanceStoreService as SqliteStore, MaintenanceWrite,
};
use futures_util::{FutureExt, future::BoxFuture};
use std::{convert::Infallible, io, sync::Arc};

pub struct ControlPlugin;

impl Plugin for ControlPlugin {
    type Config = ControlConfig;
    type Input = Arc<ControlConfig>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        Control::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(Arc::new(config))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<SqliteStore>()
            .require::<SnapshotCaptureService>()
    }

    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), io::Error> {
        let store = ctx
            .service_snapshot::<SqliteStore>()
            .map_err(io::Error::other)?;
        let snapshots = ctx
            .service_snapshot::<SnapshotCaptureService>()
            .map_err(io::Error::other)?;
        let control = Arc::new(ManagedControl {
            store: store.clone(),
            snapshots,
            config: config.clone(),
            confirmations: Arc::default(),
            operations: Arc::default(),
            activity: Default::default(),
            generation: ctx.cancellation(),
        });
        let activity = control.activity.clone();
        let confirmations = control.confirmations.clone();
        ctx.defer("effect", move || async move {
            // 不撤销已接纳的事务或特权写。停写与持久阶段仍由原命令决定。
            confirmations.retire(&activity).await;
            Ok::<(), Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(Control::from_backend(ControlBackend(control))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ControlBackend(Arc<ManagedControl>);
impl MaintenanceControlBackend for ControlBackend {
    fn is_active(&self) -> bool {
        !self.0.generation.is_cancelled()
    }
    fn admit(&self) -> Result<agent_runtime_activity::DetachedWritePermit, Failure> {
        self.0.admit()
    }
    fn status(&self) -> BoxFuture<'_, Result<State, Failure>> {
        self.0.status().boxed()
    }
    fn preview(
        &self,
        action: Action,
        command: Command,
    ) -> BoxFuture<'_, Result<(String, u64), Failure>> {
        self.0.preview(action, command).boxed()
    }
    fn guard_write(&self, marker: MaintenanceWrite) -> BoxFuture<'_, Option<MaintenancePermit>> {
        self.0.guard_write(marker).boxed()
    }
    fn apply(
        &self,
        activity: agent_runtime_activity::DetachedWritePermit,
        action: Action,
        command: Command,
        digest: String,
    ) -> BoxFuture<'_, Result<State, Failure>> {
        self.0.apply(activity, action, command, digest).boxed()
    }
}

mod factory;
pub use factory::{Activation, Factory};

mod releases;
pub use releases::ReleaseQueryPlugin;
