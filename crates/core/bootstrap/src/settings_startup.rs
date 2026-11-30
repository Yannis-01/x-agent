//! Parse startup input once. Flag files are temporary inputs and are never migration targets.
use codeagent_plugin_configuration_and_feature_flags::settings::document::{
    parse_file, parse_flag,
};
use core_contracts::settings::{ConfigSource, Document};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
};
use tempfile::NamedTempFile;

const FLAG_ENV: &str = "CODEAGENT3_FLAG_SETTINGS_PATH";

#[derive(Clone, Default)]
pub struct WorkspaceSettingsInput {
    pub enabled_sources: Option<Vec<ConfigSource>>,
    pub flag_document: Option<Document>,
    pub inherited_document: Option<Document>,
}

impl WorkspaceSettingsInput {
    pub fn parse(settings: Option<&OsStr>, sources: Option<&str>) -> io::Result<Self> {
        let flag_document = settings
            .map(|raw| {
                if let Some(text) = raw.to_str() {
                    let trimmed = text.trim_start();
                    if trimmed.starts_with(['{', '[']) {
                        return parse_flag(trimmed).map_err(invalid);
                    }
                }
                read_flag(Path::new(raw))
            })
            .transpose()?;
        let enabled_sources = sources.map(parse_sources).transpose()?;
        Ok(Self {
            enabled_sources,
            flag_document,
            inherited_document: None,
        })
    }

    /// Only a child explicitly launched in inheritance mode should call this.
    pub fn inherit_child(mut self, path: Option<&OsStr>) -> io::Result<Self> {
        let path =
            path.ok_or_else(|| invalid("managed child is missing CODEAGENT3_FLAG_SETTINGS_PATH"))?;
        self.inherited_document = if path.is_empty() {
            None
        } else {
            Some(read_flag(Path::new(path))?)
        };
        Ok(self)
    }
}

fn read_flag(path: &Path) -> io::Result<Document> {
    parse_file(&fs::read(path)?).map_err(invalid)
}

fn invalid(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

fn parse_sources(value: &str) -> io::Result<Vec<ConfigSource>> {
    let mut enabled = Vec::new();
    if value.is_empty() {
        return Ok(enabled);
    }
    for word in value.split(',').map(str::trim) {
        let layer = match word {
            "user" | "userSettings" => ConfigSource::User,
            "userLocalSettings" => ConfigSource::UserLocal,
            "additionalSettings" => ConfigSource::Additional,
            "project" | "projectSettings" => ConfigSource::Project,
            "local" | "localSettings" => ConfigSource::Local,
            _ => return Err(invalid(format!("unknown file source {word:?}"))),
        };
        if !enabled.contains(&layer) {
            enabled.push(layer);
        }
    }
    enabled.sort_unstable();
    Ok(enabled)
}

/// Keep this guard alive until the managed child has consumed its startup input.
pub struct ChildSettingsFile(Option<NamedTempFile>);
impl ChildSettingsFile {
    pub(crate) fn attach(command: &mut Command, input: Option<&Document>) -> io::Result<Self> {
        use sha2::{Digest, Sha256};
        let file = if let Some(document) = input {
            let bytes = serde_json::to_vec(document)?;
            let prefix = format!("codeagent-settings-{:x}-", Sha256::digest(&bytes));
            let mut builder = tempfile::Builder::new();
            builder.prefix(&prefix);
            let mut file = builder.make(codeagent_plugin_configuration_and_feature_flags::settings::storage::create_private_file)?;
            file.write_all(&bytes)?;
            file.flush()?;
            Some(file)
        } else {
            None
        };
        command.env(
            FLAG_ENV,
            file.as_ref()
                .map(|f| f.path().as_os_str())
                .unwrap_or_default(),
        );
        command.arg("--inherit-settings");
        Ok(Self(file))
    }

    pub fn path(&self) -> Option<&Path> {
        self.0.as_ref().map(|file| file.path())
    }
}
