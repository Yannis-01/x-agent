//! Installation-root discovery for the launcher, updater, and update orchestration.

use super::{ReleaseInstall, installation::read_public_key};
use std::{
    env,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
};

const ROOT_OVERRIDE: &str = "CODEAGENT_RELEASE_ROOT";
const INSTALL_DIR: &str = "CLI_INSTALL_DIR";
const LEGACY_INSTALL_DIR: &str = "CODEAGENTCLI_INSTALL_DIR";

pub fn configured_release_root() -> io::Result<Option<PathBuf>> {
    root_from_environment(&[ROOT_OVERRIDE, INSTALL_DIR])
}

pub fn resolve_tool_root(
    explicit: Option<OsString>,
    include_legacy_uninstall_root: bool,
) -> io::Result<PathBuf> {
    if let Some(root) = explicit {
        return Ok(PathBuf::from(root));
    }
    let configured = if include_legacy_uninstall_root {
        root_from_environment(&[ROOT_OVERRIDE, LEGACY_INSTALL_DIR, INSTALL_DIR])
    } else {
        configured_release_root()
    }?;
    if let Some(root) = configured {
        return Ok(root);
    }

    installed_tool_root()?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "supply --root or run the tool from an installed release",
        )
    })
}

/// Locate the installation for the historical updater invocation.
pub fn resolve_legacy_prepare_root(explicit: Option<OsString>) -> io::Result<PathBuf> {
    if let Some(root) = explicit {
        return Ok(PathBuf::from(root));
    }
    if let Some(root) = configured_release_root()? {
        return Ok(root);
    }
    if let Some(root) = installed_tool_root()? {
        return Ok(root);
    }
    #[cfg(windows)]
    if let Some(root) = root_from_environment(&["LOCALAPPDATA"])?
        && (root.join("current.json").is_file() || read_public_key(&root)?.is_some())
    {
        return Ok(root);
    }
    Ok(home_directory()?.join(".cac"))
}

pub(super) fn legacy_config_directory() -> io::Result<Option<PathBuf>> {
    let Some(value) = crate::env_access::ENVIRONMENT
        .var_os("CODEAGENT3_CONFIG_DIR")
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let path = PathBuf::from(value);
    if let Ok(relative) = path.strip_prefix("~") {
        return Ok(Some(home_directory()?.join(relative)));
    }
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CODEAGENT3_CONFIG_DIR must name an absolute directory",
        ));
    }
    Ok(Some(path))
}

pub(super) fn home_directory() -> io::Result<PathBuf> {
    env::home_dir()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "release user home is unavailable"))
}

fn installed_tool_root() -> io::Result<Option<PathBuf>> {
    let executable = env::current_exe()?.canonicalize()?;
    if let Some(root) = executable
        .parent()
        .filter(|bin| bin.file_name() == Some(OsStr::new("bin")))
        .and_then(Path::parent)
    {
        if read_public_key(root)?.is_some() {
            return ReleaseInstall::open_managed(root).map(|install| Some(install.root));
        }
        let install = ReleaseInstall::open_existing(root)?;
        for name in ["current.json", "previous.json"] {
            if install.bootable_pointer(name)?.is_some() {
                return Ok(Some(install.root));
            }
        }
    }
    Ok(None)
}

fn root_from_environment(keys: &[&str]) -> io::Result<Option<PathBuf>> {
    for key in keys {
        if let Some(root) = crate::env_access::ENVIRONMENT
            .var_os(key)
            .filter(|value| !value.is_empty())
        {
            let root = PathBuf::from(root);
            if !root.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{key} must be an absolute installation directory"),
                ));
            }
            return Ok(Some(root));
        }
    }
    Ok(None)
}
