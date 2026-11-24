//! 将产物入口绑定到持久化和授权的就绪代次。

use super::{ArtifactFiles, ArtifactGateway, ArtifactRuntime, PLUGIN_ID, WorkerArtifactDriver};
use crate::{
    ServerState, service::critical_policy::PolicyService, side_effects::EffectLedgerService,
};
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, Service};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    fs::File,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) struct ArtifactPluginConfig {
    pub(super) state: ServerState,
    pub(super) files: ArtifactFiles,
    pub(super) permissions: BTreeSet<String>,
    pub(super) worker: Option<WorkerArtifactDriver>,
    pub(super) instance_lock: Arc<File>,
}

pub(crate) struct ArtifactPlugin;

impl Service for ArtifactGateway {
    const NAME: &'static str = PLUGIN_ID;
}

impl Plugin for ArtifactPlugin {
    type Config = ArtifactPluginConfig;
    type Input = ArtifactPluginConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ArtifactGateway::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<PolicyService>()
            .require::<EffectLedgerService>()
    }

    async fn apply(
        &self,
        context: ApplyContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let mut state = config.state.clone();
        state.bind_policy(
            context
                .try_service::<PolicyService>()
                .map_err(io::Error::other)?,
        )?;
        // 将派发和审批绑定到这次装配解析到的账本，旧句柄不能借用新代次。
        state.bind_effect_ledger(
            context
                .try_service::<EffectLedgerService>()
                .map_err(io::Error::other)?,
        );
        let runtime = Arc::new(ArtifactRuntime {
            state,
            files: config.files.clone(),
            permissions: config.permissions.clone(),
            worker: config.worker.clone(),
            activity: Arc::default(),
            generation: context.cancellation(),
            drain_deadline: Mutex::default(),
            _instance_lock: config.instance_lock.clone(),
        });
        let retiring = runtime.clone();
        context
            .effect(move || async move { retiring.close_and_drain(Duration::from_secs(1)).await })
            .map_err(io::Error::other)?;
        context
            .provide(Arc::new(ArtifactGateway(Some(runtime))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
