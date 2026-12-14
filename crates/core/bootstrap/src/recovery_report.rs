//! Recovery report HTTP handling lives in the updates-and-operations plugin.
//!
//! This module keeps the projection regression test compiled from the bootstrap
//! test target without keeping a production handler in the composition root.

#[cfg(test)]
pub(crate) use codeagent_plugin_session_management::storage::{RecoveryEvidence, RecoveryIssue};

#[cfg(test)]
fn project(
    evidence: &RecoveryEvidence,
    startup_maintenance: bool,
) -> codeagent_plugin_updates_and_operations::recovery::ReportView {
    codeagent_plugin_updates_and_operations::recovery::project(evidence, startup_maintenance)
}

#[cfg(test)]
#[path = "../tests/unit/recovery_report/tests.rs"]
mod tests;
