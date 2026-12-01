use crate::greeting::GreetingService;
use cordis_rs::{PluginRunContext, ResourceError, Service, sdk::FunctionPlugin};
use std::sync::Arc;

impl Service for GreetingService {
    const NAME: &'static str = "tutorial.greeting";
}

pub fn greeting_plugin() -> FunctionPlugin<String> {
    FunctionPlugin::new(
        GreetingService::NAME,
        |ctx: PluginRunContext, prefix: Arc<String>| async move {
            ctx.provide(Arc::new(GreetingService {
                prefix: (*prefix).clone(),
            }))?;
            Ok::<(), ResourceError>(())
        },
    )
}
