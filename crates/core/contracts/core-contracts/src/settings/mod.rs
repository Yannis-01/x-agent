//! Workspace settings contracts. Storage and business validators are supplied by plugins.
mod field;
mod hash;
mod mutation;
mod shape;
mod validation;
pub use field::*;
pub use hash::*;
pub use mutation::*;
pub use shape::{ValueShape, declared_fields};
pub use validation::validate_registered_fields;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

pub type Document = Map<String, Value>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkspaceHandle(String);
impl WorkspaceHandle {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ConfigSource {
    #[serde(rename = "pluginSettings")]
    Plugin,
    #[serde(rename = "userSettings")]
    User,
    #[serde(rename = "userLocalSettings")]
    UserLocal,
    #[serde(rename = "additionalSettings")]
    Additional,
    #[serde(rename = "projectSettings")]
    Project,
    #[serde(rename = "localSettings")]
    Local,
    #[serde(rename = "flagSettings")]
    Flag,
}

impl ConfigSource {
    pub const ALL: [Self; 7] = [
        Self::Plugin,
        Self::User,
        Self::UserLocal,
        Self::Additional,
        Self::Project,
        Self::Local,
        Self::Flag,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WritableSource {
    #[serde(rename = "userSettings")]
    User,
    #[serde(rename = "userLocalSettings")]
    UserLocal,
    #[serde(rename = "projectSettings")]
    Project,
    #[serde(rename = "localSettings")]
    Local,
}

impl From<WritableSource> for ConfigSource {
    fn from(value: WritableSource) -> Self {
        match value {
            WritableSource::User => Self::User,
            WritableSource::UserLocal => Self::UserLocal,
            WritableSource::Project => Self::Project,
            WritableSource::Local => Self::Local,
        }
    }
}

impl TryFrom<ConfigSource> for WritableSource {
    type Error = SettingsError;
    fn try_from(value: ConfigSource) -> Result<Self, Self::Error> {
        match value {
            ConfigSource::User => Ok(Self::User),
            ConfigSource::UserLocal => Ok(Self::UserLocal),
            ConfigSource::Project => Ok(Self::Project),
            ConfigSource::Local => Ok(Self::Local),
            _ => Err(SettingsError::InvalidTarget(format!(
                "{value:?} is read-only"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerStatus {
    Included,
    Disabled,
    Missing,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDiagnostic {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ConfigSource>,
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigLayer {
    pub source: ConfigSource,
    pub status: LayerStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<Document>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<LayerHash>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerConfigView {
    #[serde(flatten)]
    pub layer: ConfigLayer,
    pub effective_hash: EffectiveHash,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<FieldDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfigView {
    pub effective: Document,
    pub effective_hash: EffectiveHash,
    pub layers: Vec<ConfigLayer>,
    pub diagnostics: Vec<FieldDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigRead {
    Workspace(WorkspaceConfigView),
    Layer(LayerConfigView),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingsError {
    SourceDisabled {
        source: ConfigSource,
    },
    LayerHashConflict {
        source: WritableSource,
        expected_hash: LayerHash,
        current_hash: LayerHash,
    },
    FieldOwnershipConflict {
        path: String,
        requested_owner: String,
        registered_owner: String,
    },
    InvalidMigrationValue {
        source: ConfigSource,
        owner: String,
        from: String,
        to: String,
        expected: Box<str>,
        actual_type: Box<str>,
    },
    CommitUnconfirmed {
        source: WritableSource,
        stage: String,
    },
    LockTimeout {
        source: WritableSource,
    },
    Validation(Vec<FieldDiagnostic>),
    UnknownWorkspace,
    InvalidRequest(String),
    InvalidTarget(String),
    SourceSyntax(String),
    Unavailable(String),
    Storage(String),
    SourceBusy(String),
    PostCommit {
        source: WritableSource,
        stage: String,
        hash: LayerHash,
    },
    PartialGlobal {
        user_status: String,
        global_status: String,
        message: String,
    },
}
impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceDisabled { source } => write!(f, "Settings source {source:?} is disabled"),
            Self::LayerHashConflict { source, .. } => {
                write!(f, "Settings source {source:?} changed since it was read")
            }
            Self::FieldOwnershipConflict {
                path,
                requested_owner,
                registered_owner,
            } => write!(
                f,
                "{requested_owner} cannot register {path}, owned by {registered_owner}"
            ),
            Self::InvalidMigrationValue {
                owner, from, to, ..
            } => write!(f, "{owner} could not convert {from} to {to}"),
            Self::CommitUnconfirmed { source, stage } => write!(
                f,
                "Settings commit for {source:?} needs verification after {stage}"
            ),
            Self::LockTimeout { source } => {
                write!(f, "Timed out acquiring settings lock for {source:?}")
            }
            Self::Validation(diagnostics) => write!(
                f,
                "Settings validation reported {} issue(s)",
                diagnostics.len()
            ),
            Self::UnknownWorkspace => write!(f, "Unknown workspace settings handle"),
            Self::PartialGlobal { message, .. } => f.write_str(message),
            Self::PostCommit { source, stage, .. } => write!(
                f,
                "Settings for {source:?} were saved, but {stage} needs attention"
            ),
            Self::InvalidRequest(msg)
            | Self::InvalidTarget(msg)
            | Self::SourceSyntax(msg)
            | Self::Unavailable(msg)
            | Self::SourceBusy(msg)
            | Self::Storage(msg) => f.write_str(msg),
        }
    }
}
impl std::error::Error for SettingsError {}
