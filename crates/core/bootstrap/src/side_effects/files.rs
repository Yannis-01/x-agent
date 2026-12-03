#[cfg(test)]
pub(super) use codeagent_plugin_agent_runtime::v1::effects::artifact::hash;
#[cfg(test)]
use std::io;
pub(crate) use tool_execution_contracts::artifact::MAX_ARTIFACT_BYTES;
pub(super) use tool_execution_contracts::services::ArtifactFiles;
#[cfg(test)]
#[path = "../../tests/unit/side_effects/files/tests.rs"]
mod tests;
