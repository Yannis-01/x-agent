//! 将产物入口绑定到持久化和授权的就绪代次。

use crate::v1::effects::artifact::{
    ArtifactContext, ArtifactRuntime, ManagedArtifactApi, ManagedArtifactGateway,
};
use authorization_and_approval_contracts::services::PolicyService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use observability_service_contracts::services::ToolTelemetryService;
use session_management_contracts::services::EffectLedgerService;
use std::{
    collections::BTreeSet,
    convert::Infallible,
    fs::File,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tool_execution_contracts::services::{ArtifactFiles, ArtifactGateway, ArtifactWorker};

pub struct ArtifactPluginConfig {
    pub expected_policy: authorization_and_approval_contracts::services::GatewaySourceId,
    pub telemetry: Option<Arc<ToolTelemetryService>>,
    pub files: ArtifactFiles,
    pub permissions: BTreeSet<String>,
    pub worker: Option<Arc<dyn ArtifactWorker>>,
    pub instance_lock: Arc<File>,
    #[cfg(test)]
    pub(crate) capture: Option<Arc<Mutex<Option<std::sync::Weak<ArtifactRuntime>>>>>,
}

pub struct ArtifactPlugin;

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
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let policy = context
            .service_snapshot::<PolicyService>()
            .map_err(io::Error::other)?;
        if !policy
            .gateway_source()
            .is_some_and(|source| source.same_source(&config.expected_policy))
        {
            return Err(io::Error::other(
                "Policy service has a different capability gateway",
            ));
        }
        let ledger = context
            .service_snapshot::<EffectLedgerService>()
            .map_err(io::Error::other)?;
        let state = ArtifactContext {
            policy,
            ledger,
            telemetry: config.telemetry.clone(),
        };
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
        #[cfg(test)]
        if let Some(capture) = &config.capture {
            *capture.lock().unwrap() = Some(Arc::downgrade(&runtime));
        }
        let retiring = runtime.clone();
        context
            .defer("effect", move || async move {
                retiring.close_and_drain(Duration::from_secs(1)).await
            })
            .map_err(io::Error::other)?;
        context
            .provide(Arc::new(ArtifactGateway::from_backend(ManagedArtifactApi(
                ManagedArtifactGateway(Some(runtime)),
            ))))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
