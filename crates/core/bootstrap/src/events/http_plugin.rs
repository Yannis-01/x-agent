//! Host handlers supplied to the SDK integration HTTP plugin.
use crate::ServerState;
use axum::handler::Handler;
use codeagent_plugin_sdk_integration::plugin::event_http::EventHttpConfig;
pub(crate) use codeagent_plugin_sdk_integration::plugin::event_http::EventHttpPlugin as Plugin;
pub(crate) fn config(state: ServerState) -> EventHttpConfig {
    let instance = state.clone();
    let snapshot = state.clone();
    EventHttpConfig {
        instance: std::sync::Arc::new(move |request| {
            Box::pin(super::stream_instance_events.call(request, instance.clone()))
        }),
        snapshot: std::sync::Arc::new(move |request| {
            Box::pin(super::event_snapshot.call(request, snapshot.clone()))
        }),
        global: std::sync::Arc::new(move |request| {
            Box::pin(super::stream_global_events.call(request, state.clone()))
        }),
    }
}
