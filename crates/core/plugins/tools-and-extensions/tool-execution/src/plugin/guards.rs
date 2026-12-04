//! Independently owned direct guards on exact Runtime registrations.
use cordis_plugin_sdk::*;
use core_contracts::*;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tool_execution_contracts::*;
use tool_execution_contracts::{
    ToolGuard, ToolGuardRegistration, ToolRegistration, ToolRuntimeError,
};
use tool_execution_contracts::{ToolGuardBinding, ToolRuntimeService};

#[derive(Clone)]
pub struct ToolGuardConfig {
    pub target: ToolRegistration,
    pub guard: ToolGuard,
}
pub struct ToolGuardPlugin;
#[derive(Default)]
struct Owned {
    closed: bool,
    registration: Option<ToolGuardRegistration>,
}
impl Plugin for ToolGuardPlugin {
    type Config = ToolGuardConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = super::runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "tool.execute.guard"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let producer = context
            .context()
            .fiber()
            .ok_or(ToolRuntimeError::Unavailable)?;
        let owned = Arc::new(Mutex::new(Owned::default()));
        let (retiring, service) = (owned.clone(), runtime.clone());
        context
            .defer("runtime-exact-guard", move || async move {
                let registration = {
                    let mut owned = retiring.lock().map_err(|_| ToolRuntimeError::Unavailable)?;
                    owned.closed = true;
                    owned.registration.take()
                };
                match registration {
                    Some(registration) => match service.unregister_guard(&registration) {
                        Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                        Err(error) => Err(error),
                    },
                    None => Ok(()),
                }
            })
            .map_err(ResourceError::from)?;
        // Registration observes diagnostics; never hold the ownership receipt
        // lock while calling the Service or destroying a domain callback.
        let registration = runtime.register_guard(ToolGuardBinding::new(
            config.target.clone(),
            config.guard.clone(),
            context.cancellation(),
            producer,
        ))?;
        let published = if let Ok(mut owned) = owned.lock() {
            if owned.closed {
                false
            } else {
                owned.registration = Some(registration.clone());
                true
            }
        } else {
            false
        };
        if !published {
            runtime.unregister_guard(&registration)?;
            return Err(ToolRuntimeError::Unavailable.into());
        }
        Ok(())
    }
}
