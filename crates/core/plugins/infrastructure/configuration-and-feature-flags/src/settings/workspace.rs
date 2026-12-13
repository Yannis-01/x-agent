use super::storage::{FileTarget, LOCAL_CAC_GITIGNORE_RULE, LOCAL_SETTINGS_GITIGNORE_RULE};
use configuration_and_feature_flags_contracts::settings::{
    ConfigSource, SettingsError, StorageFamily, WorkspaceBinding, WritableSource,
};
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
            crate::env_access::ENVIRONMENT
                .var_os(key)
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

#[derive(Clone, Debug)]
pub(crate) struct FileLayer {
    pub target: FileTarget,
    pub source: ConfigSource,
    pub family: StorageFamily,
    pub writable: Option<WritableSource>,
    pub project_root: Option<PathBuf>,
    pub gitignore_rule: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(crate) enum Input {
    Defaults,
    Files {
        settings: Box<FileLayer>,
        cac_json: Option<Box<FileLayer>>,
    },
    Flag,
    Missing,
    Disabled,
}

impl Input {
    pub(crate) fn files(&self) -> impl Iterator<Item = &FileLayer> {
        let (first, second) = match self {
            Self::Files { settings, cac_json } => (Some(settings.as_ref()), cac_json.as_deref()),
            _ => (None, None),
        };
        first.into_iter().chain(second)
    }
}

#[derive(Debug)]
pub(crate) struct Workspace {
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
        let canonical_home = std::fs::canonicalize(&paths.home_dir).ok();
        let mut project = binding.root.clone();
        if enabled(ConfigSource::Project) || enabled(ConfigSource::Local) {
            for dir in binding
                .directory
                .ancestors()
                .take_while(|p| p.starts_with(&binding.root))
            {
                if canonical_home.as_deref() == Some(dir) {
                    continue;
                }
                let has_cac_dir = match std::fs::metadata(dir.join(".cac")) {
                    Ok(meta) if meta.is_dir() => true,
                    Ok(_) => {
                        return Err(SettingsError::InvalidRequest(
                            ".cac must be a directory".into(),
                        ));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                    Err(err) => return Err(SettingsError::Storage(err.to_string())),
                };
                let has_cac_json = match std::fs::metadata(dir.join(".cac.json")) {
                    Ok(meta) if meta.is_file() => true,
                    Ok(_) => {
                        return Err(SettingsError::InvalidRequest(
                            ".cac.json must be a file".into(),
                        ));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                    Err(err) => return Err(SettingsError::Storage(err.to_string())),
                };
                let has_cac_local = match std::fs::metadata(dir.join(".cac.local.json")) {
                    Ok(meta) if meta.is_file() => true,
                    Ok(_) => {
                        return Err(SettingsError::InvalidRequest(
                            ".cac.local.json must be a file".into(),
                        ));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                    Err(err) => return Err(SettingsError::Storage(err.to_string())),
                };
                if has_cac_dir || has_cac_json || has_cac_local {
                    project = dir.to_owned();
                    break;
                }
            }
        }
        // Discovery skips home, but the workspace root can itself be home.
        // Reserve its user files even when User or UserLocal is disabled.
        let at_home = canonical_home.as_deref() == Some(project.as_path());
        let uses_user_settings = at_home
            && (paths.user_dir == paths.home_dir.join(".cac")
                || std::fs::canonicalize(&paths.user_dir).is_ok_and(|user| {
                    std::fs::canonicalize(project.join(".cac")).is_ok_and(|dir| dir == user)
                }));
        let mut layers = Vec::new();
        for source in ConfigSource::ALL {
            let file = |root: &Path,
                        path: PathBuf,
                        family: StorageFamily,
                        writable: Option<WritableSource>,
                        gitignore_rule: Option<&'static str>|
             -> Result<Box<FileLayer>, SettingsError> {
                Ok(Box::new(FileLayer {
                    target: FileTarget::resolve(root, &path)?,
                    source,
                    family,
                    writable,
                    project_root: matches!(source, ConfigSource::Project | ConfigSource::Local)
                        .then(|| project.clone()),
                    gitignore_rule,
                }))
            };
            use ConfigSource::*;
            let input = match source {
                Plugin => Input::Defaults,
                Flag => Input::Flag,
                _ if !enabled(source) => Input::Disabled,
                User => Input::Files {
                    settings: file(
                        &paths.user_dir,
                        paths.user_dir.join("settings.json"),
                        StorageFamily::Settings,
                        Some(WritableSource::User),
                        None,
                    )?,
                    cac_json: Some(file(
                        &paths.home_dir,
                        paths.home_dir.join(".cac.json"),
                        StorageFamily::CacJson,
                        Some(WritableSource::User),
                        None,
                    )?),
                },
                UserLocal => Input::Files {
                    settings: file(
                        &paths.user_dir,
                        paths.user_dir.join("settings.local.json"),
                        StorageFamily::Settings,
                        Some(WritableSource::UserLocal),
                        None,
                    )?,
                    cac_json: None,
                },
                Additional => match &paths.additional_dir {
                    Some(dir) => Input::Files {
                        settings: file(
                            dir,
                            dir.join("settings.json"),
                            StorageFamily::Settings,
                            None,
                            None,
                        )?,
                        cac_json: None,
                    },
                    None => Input::Missing,
                },
                Project | Local if uses_user_settings => Input::Missing,
                Project => Input::Files {
                    settings: file(
                        &binding.root,
                        project.join(".cac/settings.json"),
                        StorageFamily::Settings,
                        Some(WritableSource::Project),
                        None,
                    )?,
                    cac_json: (!at_home)
                        .then(|| {
                            file(
                                &binding.root,
                                project.join(".cac.json"),
                                StorageFamily::CacJson,
                                Some(WritableSource::Project),
                                None,
                            )
                        })
                        .transpose()?,
                },
                Local => Input::Files {
                    settings: file(
                        &binding.root,
                        project.join(".cac/settings.local.json"),
                        StorageFamily::Settings,
                        Some(WritableSource::Local),
                        Some(LOCAL_SETTINGS_GITIGNORE_RULE),
                    )?,
                    cac_json: Some(file(
                        &binding.root,
                        project.join(".cac.local.json"),
                        StorageFamily::CacJson,
                        Some(WritableSource::Local),
                        Some(LOCAL_CAC_GITIGNORE_RULE),
                    )?),
                },
            };
            layers.push((source, input));
        }
        // Requests in different directories share a handle when they resolve to the same project.
        binding.directory = project;
        Ok(Self { binding, layers })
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
    let path = std::fs::canonicalize(path).map_err(|error| {
        // 调用方给出的目录不存在是入参错误；其余读写故障才视为存储故障。
        if error.kind() == std::io::ErrorKind::NotFound {
            SettingsError::InvalidRequest(
                "workspace root and working directory must be existing directories".into(),
            )
        } else {
            SettingsError::Storage(error.to_string())
        }
    })?;
    if !path.is_dir() {
        return Err(SettingsError::InvalidRequest(
            "workspace root and working directory must be directories".into(),
        ));
    }
    Ok(path)
}
