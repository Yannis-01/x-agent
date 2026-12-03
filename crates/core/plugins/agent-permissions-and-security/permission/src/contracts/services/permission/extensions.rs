//! Declare business extensions using Cordis-owned services and listeners.
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ServiceRef};
use std::sync::{Arc, Mutex};

macro_rules! declare_extension {
    ($service:ident, $event:ident, $port:path, $name:literal, $event_name:literal, $provide:ident, $discover:ident) => {
        #[doc = "A Cordis service containing one business contribution."]
        pub struct $service(pub(crate) Arc<dyn $port>);
        impl cordis_plugin_sdk::Service for $service { const NAME: &'static str = $name; }
        pub(crate) struct $event;
        impl cordis_plugin_sdk::Event for $event {
            const NAME: &'static str = $event_name;
            type Args = Arc<Mutex<Vec<ServiceRef<$service>>>>;
            type Output = ();
        }
        #[doc = "Declare a contribution in its own Cordis service realm; the base owns registration and cleanup."]
        pub fn $provide(ctx: &PluginRunContext, backend: Arc<dyn $port>) -> Result<(), std::io::Error> {
            let realm = ctx.context().new_realm::<$service>();
            let scope = ctx.with_realm::<$service>(realm).map_err(std::io::Error::other)?;
            scope.provide(Arc::new($service(backend))).map_err(std::io::Error::other)?;
            ctx.on::<$event>(Listener::observer_sync(move |_, result: Arc<Mutex<Vec<ServiceRef<$service>>>>| {
                let reference = scope.get::<$service>().map_err(cordis_plugin_sdk::CallbackError::with_source)?;
                let mut result = result.lock().map_err(|_| cordis_plugin_sdk::CallbackError::new("extension discovery poisoned"))?;
                result.try_reserve(1).map_err(cordis_plugin_sdk::CallbackError::with_source)?;
                result.push(reference);
                Ok(())
            }).options(ListenerOptions::global())).map_err(std::io::Error::other)?;
            Ok(())
        }
        pub(crate) async fn $discover(ctx: &cordis_plugin_sdk::Context) -> Result<Vec<ServiceRef<$service>>, std::io::Error> {
            let result = Arc::new(Mutex::new(Vec::new()));
            ctx.notify_serial::<$event>(cordis_plugin_sdk::EventRouting::Broadcast, result.clone()).await.map_err(std::io::Error::other)?;
            let mut guard = result.lock().map_err(|_| std::io::Error::other("extension discovery poisoned"))?;
            Ok(std::mem::take(&mut *guard))
        }
    };
}

declare_extension!(
    ModeService,
    DiscoverModes,
    crate::contracts::permission::PermissionMode,
    "codeagent.permission.mode",
    "codeagent.permission.discover_modes",
    provide_mode,
    discover_modes
);
declare_extension!(
    PolicyContributionService,
    DiscoverPolicies,
    crate::contracts::permission::PermissionPolicy,
    "codeagent.permission.policy",
    "codeagent.permission.discover_policies",
    provide_policy,
    discover_policies
);
declare_extension!(
    MatcherService,
    DiscoverMatchers,
    crate::contracts::permission_rules::RuleMatcher,
    "codeagent.permission.matcher",
    "codeagent.permission.discover_matchers",
    provide_matcher,
    discover_matchers
);
