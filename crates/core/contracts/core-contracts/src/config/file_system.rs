//! Startup settings for the built-in filesystem and its policy provider.

use crate::fs::FileAccessPolicy;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct CorePrimitives {
    pub fs: FileSystemProfile,
}

impl CorePrimitives {
    pub(super) fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSystemBackend {
    Local,
    #[default]
    Sandboxed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileSystemProfile {
    pub backend: FileSystemBackend,
    pub cwd: Option<PathBuf>,
    pub max_text_bytes: usize,
    pub diff_basis_max_bytes: usize,
    pub max_dir_entries: usize,
    pub observation_policy: FsObservationProfile,
}

impl Default for FileSystemProfile {
    fn default() -> Self {
        Self {
            backend: FileSystemBackend::Sandboxed,
            cwd: None,
            max_text_bytes: 16 * 1024 * 1024,
            diff_basis_max_bytes: 10 * 1024 * 1024,
            max_dir_entries: 4096,
            observation_policy: FsObservationProfile::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FsObservationProfile {
    pub enabled: bool,
    pub max_observed_targets_per_session: usize,
    pub max_sessions: usize,
}

impl Default for FsObservationProfile {
    fn default() -> Self {
        Self {
            enabled: true,
            max_observed_targets_per_session: 4096,
            max_sessions: 256,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileAccessProfile {
    pub default: FileAccessPolicy,
    pub workspaces: BTreeMap<String, FileAccessPolicy>,
}

impl FileAccessProfile {
    pub(super) fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// Whether the default policy or any workspace grants more than in `prior`. The
    /// code default states no authorization, so the first layer that states one
    /// establishes the policy and later layers can only narrow it. A workspace
    /// dropped from this layer falls back to its default policy here.
    pub fn widens(&self, prior: &Self) -> bool {
        if *prior == Self::default() {
            return false;
        }
        self.default.widens(&prior.default)
            || self
                .workspaces
                .iter()
                .any(|(workspace, policy)| policy.widens(effective(prior, workspace)))
            || prior
                .workspaces
                .iter()
                .any(|(workspace, policy)| effective(self, workspace).widens(policy))
    }
}

fn effective<'a>(profile: &'a FileAccessProfile, workspace: &str) -> &'a FileAccessPolicy {
    profile
        .workspaces
        .get(workspace)
        .unwrap_or(&profile.default)
}
