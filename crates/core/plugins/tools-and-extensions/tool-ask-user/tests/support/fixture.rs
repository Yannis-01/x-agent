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
pub fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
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
