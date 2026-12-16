//! Resolve an invocation's read-only settings before the command framework or TUI sees argv.
use super::{flag_file, resident_data_dir, settings_args};
use codeagent_plugin_configuration_and_feature_flags::{
    StartupSettings, settings::canonical::layer_hash,
};
use configuration_and_feature_flags_contracts::settings::ConfigSource;
use core_bootstrap_runtime::host::FLAG_SETTINGS_PATH;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Default)]
pub(super) struct LaunchSettings {
    pub(super) startup: StartupSettings,
    pub(super) path: Option<PathBuf>,
}

impl LaunchSettings {
    pub(super) fn parse(args: &mut Vec<OsString>) -> Result<Self, String> {
        let selected = settings_args::extract(args)?;
        if !selected.accept_inherited {
            return Ok(Self::default());
        }
        // An external Core cannot receive a local path or a process-wide override.
        if env::var_os("CODEAGENT_SERVER_URL").is_some()
            && !args
                .iter()
                .take_while(|arg| *arg != "--")
                .any(|arg| arg == "-p" || arg == "--print")
        {
            if selected.settings.is_some() || selected.sources.is_some() {
                return Err("--settings and --setting-sources require a local Core".into());
            }
            return Ok(Self::default());
        }
        let mut settings = match selected.settings {
            Some(input) => Self::load(&input, true)?,
            None => Self::inherited()?,
        };
        settings.startup.enabled_sources = selected.sources;
        Ok(settings)
    }

    pub(super) fn inherited() -> Result<Self, String> {
        match env::var_os(FLAG_SETTINGS_PATH).filter(|value| !value.is_empty()) {
            Some(path) => Self::load(&path, false),
            None => Ok(Self::default()),
        }
    }

    fn load(input: &std::ffi::OsStr, inline_allowed: bool) -> Result<Self, String> {
        let (document, path) = flag_file::load(input, inline_allowed)?;
        Ok(Self {
            startup: StartupSettings {
                flag_document: Some(document),
                enabled_sources: None,
            },
            path: Some(path),
        })
    }

    pub(super) fn data_directory(&self) -> io::Result<LaunchDirectory> {
        let root = resident_data_dir::default_data_dir()?;
        if !self.startup.is_active() {
            return Ok(LaunchDirectory {
                path: root,
                _lease: None,
            });
        }
        // A resident has one Settings mount for all attached clients. A flagged
        // invocation needs its own service, without taking the resident's DB lock.
        // Persist history across launches using the content, never the raw argv.
        let mut key = Sha256::new();
        key.update(b"cli-settings-v1");
        if let Some(flag) = &self.startup.flag_document {
            key.update(layer_hash(flag).map_err(io::Error::other)?.as_bytes());
        }
        if let Some(sources) = &self.startup.enabled_sources {
            key.update(ConfigSource::ALL.map(|source| u8::from(sources.contains(&source))));
        }
        let parent = root.join("cli-settings");
        private_directory(&parent)?;
        // Leave room for encoded project names and session IDs on Windows.
        let digest = format!("{:x}", key.finalize());
        let group = parent.join(&digest[..32]);
        private_directory(&group)?;
        // A concurrent invocation with identical settings must not share a writable
        // session store. Reuse the first idle slot after the previous launch exits.
        for index in 0..=u32::MAX {
            let slot = group.join(index.to_string());
            private_directory(&slot)?;
            match core_bootstrap_runtime::host::lock_data_dir(&slot) {
                Ok(file) => {
                    let path = slot.join("core");
                    private_directory(&path)?;
                    return Ok(LaunchDirectory {
                        path,
                        _lease: Some(file),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no idle CLI settings data directory"))
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    core_bootstrap_runtime::host::create_data_dir(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || flag_file::redirected(&metadata) {
        return Err(io::Error::other("invalid CLI settings data directory"));
    }
    #[cfg(unix)]
    super::resident::validate_private_directory(path)?;
    Ok(())
}

pub(super) struct LaunchDirectory {
    pub(super) path: PathBuf,
    _lease: Option<fs::File>,
}
