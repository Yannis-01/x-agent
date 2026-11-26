use super::{DependencyError, HostCompatibilityError, ManifestError, PluginIdentity};
use std::sync::Arc;
use thiserror::Error;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteState {
    Candidate,
    Routed,
    Draining,
    Disabled,
    Revoked,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum RouteError {
    #[error("package was not issued by the trusted package verifier")]
    UnverifiedPackage,
    #[error("plugin version is already registered")]
    Duplicate,
    #[error("plugin version was not found")]
    NotFound,
    #[error("plugin version is not in the expected route state")]
    InvalidState,
    #[error("no routed version is available for the plugin")]
    NoRoutedVersion,
    #[error("turn already has a fixed plugin version")]
    TurnAlreadyPinned,
    #[error("the current plugin route changed before rollback")]
    StaleRoute,
    #[error("active turns are still pinned to this plugin version")]
    DrainInProgress,
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    IncompatibleHost(#[from] HostCompatibilityError),
    #[error(transparent)]
    Dependencies(#[from] DependencyError),
    #[error("the selected load plan no longer matches the routing catalog")]
    StaleLoadPlan,
    #[error("load-plan service is not ready: {0}")]
    DependencyNotReady(String),
    #[error("candidate outcome belongs to an expired or different startup attempt")]
    StaleCandidateAttempt,
}

/// 每次启动拥有不同身份；调用方只能复制已经取得的身份，不能覆盖其标识。
#[derive(Clone, Debug)]
#[must_use]
pub struct CandidateAttempt {
    plugin: PluginIdentity,
    identity: Arc<()>,
}
impl CandidateAttempt {
    pub fn new(plugin: PluginIdentity) -> Self {
        Self {
            plugin,
            identity: Arc::new(()),
        }
    }
    pub fn plugin(&self) -> &PluginIdentity {
        &self.plugin
    }
    #[doc(hidden)]
    pub fn identity(&self) -> &Arc<()> {
        &self.identity
    }
}
