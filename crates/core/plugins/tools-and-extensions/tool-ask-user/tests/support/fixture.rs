//! Test support for this crate: a runtime limit profile, a bounded operation
//! recorder and a service lookup helper for the Cordis `ServiceRef` API.
//! All three mirror the shared fixtures in `tool-runtime`.
//!
//! Each integration test includes this file on its own, so every helper is
//! unused from the point of view of the tests that do not call it.
#![allow(dead_code)]

use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::ToolRuntimeLimits;
use cordis_plugin_sdk::{Context, Service, ServiceLookupError};
use std::{
    num::NonZeroUsize,
    sync::{Arc, OnceLock},
    time::Duration,
};

/// Resolves a published service from a Cordis context.
pub fn lookup_service<S: Service>(context: &Context) -> Result<Arc<S>, ServiceLookupError> {
    let service = context.get::<S>()?;
    Ok(Arc::clone(service.trace(context.clone()).original()))
}

/// A limit profile sized for a single-tool test runtime.
pub fn limits(capacity: usize) -> ToolRuntimeLimits {
    let n = |v: usize| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_active: n(capacity),
        max_notification_tasks: n(4),
        max_registrations: n(64),
        max_before_policies: n(32),
        max_guards: n(32),
        max_ask_handlers: n(32),
        max_execution_extensions: n(32),
        max_execution_tasks: n(64),
        max_input_rewriters: n(32),
        max_after_policies: n(32),
        max_after_value_bytes: n(4 * 1024 * 1024),
        max_context_entries: n(16),
        max_context_bytes: n(4096),
        governance_timeout: Duration::from_secs(2),
        max_progress_channels: n(8),
        max_progress_channel_bytes: n(64),
        max_progress_delta_bytes: n(1024),
        max_progress_tail_bytes: n(4096),
        max_progress_tail_entries: n(8),
        progress_interval: Duration::from_millis(20),
        max_error_bytes: n(128),
        max_schema_bytes: n(4096),
        max_schema_cache_entries: n(32),
        max_schema_cache_bytes: n(262_144),
        max_input_bytes: n(4096),
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        retirement_timeout: Duration::from_millis(100),
        notification_timeout: Duration::from_millis(30),
    }
}

/// One real bounded process-lifetime recorder shared by the tests in this crate.
pub fn test_recorder() -> observability_service_contracts::OperationRecorder {
    static HOST: OnceLock<OperationRecordsHost> = OnceLock::new();
    HOST.get_or_init(|| {
        let n = |v| NonZeroUsize::new(v).unwrap();
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(256),
            max_active: n(128),
            max_marks: n(32),
            max_query: n(256),
            max_storage_bytes: n(4 * 1024 * 1024),
        })
        .unwrap()
    })
    .recorder()
}
