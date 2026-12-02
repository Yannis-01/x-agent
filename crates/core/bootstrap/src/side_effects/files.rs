#[cfg(test)]
pub(super) use codeagent_plugin_agent_runtime_v2::v1::effects::artifact::hash;
pub(crate) use core_contracts::artifact::MAX_ARTIFACT_BYTES;
pub(super) use core_services::base::ArtifactFiles;
#[cfg(test)]
use std::io;
#[cfg(test)]
#[path = "../../tests/unit/side_effects/files/tests.rs"]
mod tests;
