//! Host handlers supplied to the SDK integration HTTP plugin.
use crate::ServerState;
use axum::{handler::Handler, http::Extensions};
use codeagent_plugin_sdk_integration::plugin::event_http::EventHttpConfig;
use codeagent_plugin_sdk_integration::plugin::session_events::{
    QuarantineHandler, QuarantineOutcome, SessionEventsConfig,
};
use core_contracts::RecoveryIssue;
use std::sync::Arc;

pub(crate) use codeagent_plugin_sdk_integration::plugin::event_http::EventHttpPlugin as Plugin;

pub(crate) fn config(state: ServerState) -> EventHttpConfig {
    let instance = state.clone();
    let quarantine_state = state.clone();
    let context = state.lifecycle_context();
    let quarantine: QuarantineHandler =
        Arc::new(move |extensions: &Extensions, issue: &RecoveryIssue| {
            // 维护模式保持只读；未经过宿主中间件的独立路由沿用迁移前的可写语义。
            let writable = extensions
                .get::<crate::service::LocalAccess>()
                .is_none_or(|access| !access.is_maintenance());
            if !writable {
                return QuarantineOutcome::NotAllowed;
            }
            let Some(store) = quarantine_state.storage.as_ref() else {
                return QuarantineOutcome::Unavailable;
            };
            match store.quarantine_session(issue) {
                Ok(Some(_)) => QuarantineOutcome::Isolated,
                Ok(None) => QuarantineOutcome::Stale,
                Err(_) => QuarantineOutcome::Unavailable,
            }
        });
    EventHttpConfig {
        instance: std::sync::Arc::new(move |request| {
            Box::pin(super::stream_instance_events.call(request, instance.clone()))
        }),
        global: std::sync::Arc::new(move |request| {
            Box::pin(super::stream_global_events.call(request, state.clone()))
        }),
        session_events: SessionEventsConfig {
            quarantine,
            context,
        },
    }
}
