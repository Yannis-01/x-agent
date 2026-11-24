//! 人工维护控制器随原生代次发布和退役。

use super::{Control, ControlConfig, SnapshotCaptureService, SqliteStore};
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, Service};
use std::{convert::Infallible, io, sync::Arc};

impl Service for Control {
    const NAME: &'static str = "codeagent.maintenance.control";
}

pub(in crate::service) struct ControlPlugin;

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

    async fn apply(&self, ctx: ApplyContext, config: &Self::Input) -> Result<(), io::Error> {
        let store = ctx.try_service::<SqliteStore>().map_err(io::Error::other)?;
        let snapshots = ctx
            .try_service::<SnapshotCaptureService>()
            .map_err(io::Error::other)?;
        let control = Arc::new(Control {
            store: store.as_ref().clone(),
            snapshots,
            config: config.clone(),
            confirmations: Arc::default(),
            operations: Arc::default(),
            activity: Default::default(),
            generation: ctx.cancellation(),
        });
        let activity = control.activity.clone();
        let confirmations = control.confirmations.clone();
        ctx.effect(move || async move {
            // 不撤销已接纳的事务或特权写。停写与持久阶段仍由原命令决定。
            activity.pause();
            activity.wait_for_idle().await;
            confirmations.clear();
            Ok::<(), Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(control).map_err(io::Error::other)?;
        Ok(())
    }
}
