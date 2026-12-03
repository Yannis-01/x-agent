//! Debug handles follow their provider dependency and their own generation.
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::runtime_diagnostics::CoreFiberHealth;
use core_runtime_services::{PluginFrameworkService, RuntimeSnapshotBackend};
use debug_sessions_contracts::DebugSessionsService;
use std::{convert::Infallible, sync::Arc};
pub struct DebugSessionsPlugin;
struct DebugView {
    source: Arc<PluginFrameworkService>,
    generation: GenerationCancellation,
}
impl RuntimeSnapshotBackend for DebugView {
    fn snapshot(&self) -> Option<CoreFiberHealth> {
        if self.generation.is_cancelled() {
            None
        } else {
            self.source.snapshot()
        }
    }
}
impl Plugin for DebugSessionsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        DebugSessionsService::NAME
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<PluginFrameworkService>()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), std::io::Error> {
        let source = ctx
            .service_snapshot::<PluginFrameworkService>()
            .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(DebugSessionsService::new(DebugView {
            source,
            generation: ctx.cancellation(),
        })))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
