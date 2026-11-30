use super::storage::FileTarget;
use core_contracts::settings::{ConfigSource, Document, SettingsError, WritableSource};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct SettingsPaths {
    pub user_dir: PathBuf,
    pub additional_dir: Option<PathBuf>,
    pub home_dir: PathBuf,
}

impl SettingsPaths {
    pub fn from_env() -> Result<Self, SettingsError> {
        let home_dir = std::env::home_dir().ok_or_else(|| {
            SettingsError::Unavailable("unable to determine the home directory".into())
        })?;
        let env_path = |key| {
            std::env::var_os(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Ok(Self {
            user_dir: env_path("CODEAGENT3_CONFIG_DIR").unwrap_or_else(|| home_dir.join(".cac")),
            additional_dir: env_path("CODEAGENT3_ADDITIONAL_ASSETS_DIR"),
            home_dir,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceBinding {
    pub root: PathBuf,
    pub directory: PathBuf,
    pub enabled_sources: Option<Vec<ConfigSource>>,
    pub flag_document: Option<Document>,
}

#[derive(Clone, Debug)]
pub(crate) struct FileLayer {
    pub target: FileTarget,
    pub source: ConfigSource,
    pub writable: Option<WritableSource>,
    pub project_root: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub(crate) enum Input {
    Defaults,
    File(FileLayer),
    Flag,
    Missing,
    Disabled,
}

#[derive(Debug)]
pub(crate) struct Workspace {
    pub scope: Option<String>,
    pub binding: WorkspaceBinding,
    pub layers: Vec<(ConfigSource, Input)>,
}

impl Workspace {
    pub fn resolve(
        paths: &SettingsPaths,
        mut binding: WorkspaceBinding,
    ) -> Result<Self, SettingsError> {
        binding.root = canonical_directory(&binding.root)?;
        binding.directory = canonical_directory(&binding.directory)?;
        if !binding.directory.starts_with(&binding.root) {
            return Err(SettingsError::InvalidRequest(
                "working directory is outside the workspace".into(),
            ));
        }
        if let Some(enabled) = &mut binding.enabled_sources {
            if enabled
                .iter()
                .any(|s| matches!(s, ConfigSource::Plugin | ConfigSource::Flag))
            {
                return Err(SettingsError::InvalidRequest(
                    "only file layers can be selected at startup".into(),
                ));
            }
            *enabled = ConfigSource::ALL
                .into_iter()
                .filter(|s| enabled.contains(s))
                .collect();
        }
        let enabled = |s| {
            binding
                .enabled_sources
                .as_ref()
                .is_none_or(|list| list.contains(&s))
        };
        let mut project = binding.root.clone();
        if enabled(ConfigSource::Project) || enabled(ConfigSource::Local) {
            for dir in binding
                .directory
                .ancestors()
                .take_while(|p| p.starts_with(&binding.root))
            {
                match std::fs::metadata(dir.join(".cac")) {
                    Ok(meta) if meta.is_dir() => {
                        project = dir.to_owned();
                        break;
                    }
                    Ok(_) => {
                        return Err(SettingsError::InvalidRequest(
                            ".cac must be a directory".into(),
                        ));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                    Err(err) => return Err(SettingsError::Storage(err.to_string())),
                }
            }
        }
        let mut layers = Vec::new();
        for source in ConfigSource::ALL {
            let file = |root: &Path, path: PathBuf, writable| -> Result<Input, SettingsError> {
                Ok(Input::File(FileLayer {
                    target: FileTarget::resolve(root, &path)?,
                    source,
                    writable,
                    project_root: matches!(source, ConfigSource::Project | ConfigSource::Local)
                        .then(|| project.clone()),
                }))
            };
            use ConfigSource::*;
            let input = match source {
                Plugin => Input::Defaults,
                Flag => Input::Flag,
                _ if !enabled(source) => Input::Disabled,
                User => file(
                    &paths.user_dir,
                    paths.user_dir.join("settings.json"),
                    Some(WritableSource::User),
                )?,
                UserLocal => file(
                    &paths.user_dir,
                    paths.user_dir.join("settings.local.json"),
                    Some(WritableSource::UserLocal),
                )?,
                Additional => match &paths.additional_dir {
                    Some(dir) => file(dir, dir.join("settings.json"), None)?,
                    None => Input::Missing,
                },
                Project => file(
                    &binding.root,
                    project.join(".cac/settings.json"),
                    Some(WritableSource::Project),
                )?,
                Local => file(
                    &binding.root,
                    project.join(".cac/settings.local.json"),
                    Some(WritableSource::Local),
                )?,
            };
            layers.push((source, input));
        }
        // Requests in different directories share a handle when they resolve to the same project.
        binding.directory = project;
        Ok(Self {
            scope: None,
            binding,
            layers,
        })
    }
    pub fn input(&self, source: ConfigSource) -> &Input {
        &self
            .layers
            .iter()
            .find(|(kind, _)| *kind == source)
            .expect("all seven layers")
            .1
    }
}

fn canonical_directory(path: &Path) -> Result<PathBuf, SettingsError> {
    let path = std::fs::canonicalize(path).map_err(|e| SettingsError::Storage(e.to_string()))?;
    if !path.is_dir() {
        return Err(SettingsError::InvalidRequest(
            "workspace root and working directory must be directories".into(),
        ));
    }
    Ok(path)
}
