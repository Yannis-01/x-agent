//! One real bounded process-lifetime recorder for existing regression fixtures.
//! Diagnostic acceptance tests use their own explicitly retained/queryable host.
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use std::{num::NonZeroUsize, sync::OnceLock};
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
