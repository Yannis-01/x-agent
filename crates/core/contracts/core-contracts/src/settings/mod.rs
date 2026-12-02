//! Workspace settings contracts. Storage and business validators are supplied by plugins.
mod field;
mod hash;
mod mutation;
mod number;
mod shape;
mod validation;
mod value;
pub use field::*;
pub use hash::*;
pub use mutation::*;
pub use number::SettingsNumber;
pub use shape::{ValueShape, declared_fields};
pub use validation::validate_registered_fields;
pub use value::SettingsValue;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub type Document = BTreeMap<String, SettingsValue>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkspaceHandle(String);

/// A caller supplies its known workspace root and working directory when opening settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceBinding {
    pub root: std::path::PathBuf,
    pub directory: std::path::PathBuf,
    pub enabled_sources: Option<Vec<ConfigSource>>,
    pub flag_document: Option<Document>,
}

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
#[serde(from = "LayerConfigDocument")]
pub struct LayerConfigView {
    #[serde(flatten)]
    pub layer: ConfigLayer,
    pub effective_hash: EffectiveHash,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<FieldDiagnostic>,
}

// Deserializing a flattened struct buffers its values before serde knows their types.
// Read the flat JSON fields directly so numbers can be captured from the original input.
#[derive(Deserialize)]
struct LayerConfigDocument {
    source: ConfigSource,
    status: LayerStatus,
    values: Option<Document>,
    hash: Option<LayerHash>,
    effective_hash: EffectiveHash,
    #[serde(default)]
    diagnostics: Vec<FieldDiagnostic>,
}
impl From<LayerConfigDocument> for LayerConfigView {
    fn from(doc: LayerConfigDocument) -> Self {
        Self {
            layer: ConfigLayer {
                source: doc.source,
                status: doc.status,
                values: doc.values,
                hash: doc.hash,
            },
            effective_hash: doc.effective_hash,
            diagnostics: doc.diagnostics,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfigView {
    pub effective: Document,
    pub effective_hash: EffectiveHash,
    pub layers: Vec<ConfigLayer>,
    pub diagnostics: Vec<FieldDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, try_from = "Box<serde_json::value::RawValue>")]
pub enum ConfigRead {
    Workspace(WorkspaceConfigView),
    Layer(LayerConfigView),
}

impl TryFrom<Box<serde_json::value::RawValue>> for ConfigRead {
    type Error = serde_json::Error;
    fn try_from(raw: Box<serde_json::value::RawValue>) -> Result<Self, Self::Error> {
        // Keep the workspace/layer wire format untagged, parsing each candidate
        // directly from JSON rather than buffering decimal values in serde.
        match serde_json::from_str(raw.get()) {
            Ok(workspace) => Ok(Self::Workspace(workspace)),
            Err(_) => serde_json::from_str(raw.get()).map(Self::Layer),
        }
    }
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
