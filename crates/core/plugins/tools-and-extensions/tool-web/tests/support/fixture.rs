//! Test support for this crate: a runtime limit profile, a recorder and a
//! service lookup helper for the Cordis `ServiceRef` API.
#![allow(dead_code)]

use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::PreparedPlugin;
use cordis_plugin_sdk::{Context, Service, ServiceLookupError};
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tool_execution_contracts::ToolAuthority;

/// Resolves a published service from a Cordis context.
pub fn lookup_service<S: Service>(context: &Context) -> Result<Arc<S>, ServiceLookupError> {
    let service = context.get::<S>()?;
    Ok(Arc::clone(service.trace(context.clone()).original()))
}

/// A limit profile sized for a small test runtime.
pub fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

/// One recorder shared by the tests in this crate.
pub fn recorder() -> observability_service_contracts::OperationRecorder {
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

fn n(v: usize) -> NonZeroUsize {
    NonZeroUsize::new(v).unwrap()
}

/// Mounts the tool runtime and returns its service.
pub async fn mount_runtime(
    context: &Context,
) -> Result<Arc<ToolAuthority>, Box<dyn std::error::Error>> {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(ToolRuntimeHost::new(
        Arc::clone(&authority),
        limits(),
        tokio::runtime::Handle::current(),
        recorder(),
    )?);
    context
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host)?)
        .await?;
    Ok(authority)
}
