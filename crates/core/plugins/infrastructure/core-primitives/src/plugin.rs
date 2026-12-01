//! Own admission to Core plugin mounts and drain accepted mounts at retirement.
use agent_runtime_activity::DetachedWrites;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};
use core_services::{CorePrimitivesBackend, CorePrimitivesService};
use std::{convert::Infallible, sync::Arc};
pub struct CorePrimitivesPlugin;
struct ScopedPrimitives {
    activity: DetachedWrites,
    generation: GenerationCancellation,
}
impl CorePrimitivesBackend for ScopedPrimitives {
    fn admit_mount(&self) -> Option<agent_runtime_activity::DetachedWritePermit> {
        if self.generation.is_cancelled() {
            return None;
        }
        let permit = self.activity.admit()?;
        (!self.generation.is_cancelled()).then_some(permit)
    }
    fn is_active(&self) -> bool {
        !self.generation.is_cancelled()
    }
}
impl Plugin for CorePrimitivesPlugin {
    type Config = DetachedWrites;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        CorePrimitivesService::NAME
    }
    fn prepare(&self, activity: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(activity)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        activity: &Self::Input,
    ) -> Result<(), ResourceError> {
        let retiring = activity.clone();
        ctx.defer("effect", move || async move {
            retiring.close_and_drain().await;
            Ok::<_, Infallible>(())
        })?;
        ctx.provide(Arc::new(CorePrimitivesService::new(ScopedPrimitives {
            activity: activity.clone(),
            generation: ctx.cancellation(),
        })))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};

mod file_system;
pub use file_system::{FileSystemConfig, FileSystemPlugin};

mod fs_observation_policy;
pub use fs_observation_policy::{FsObservationPolicyConfig, FsObservationPolicyPlugin};
