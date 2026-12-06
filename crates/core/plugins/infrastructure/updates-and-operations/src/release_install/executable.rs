//! Select the platform executable for installed releases and for a verified candidate.

use super::{Build, MARKER, ReleaseInstall, invalid, strict_read};
use std::{
    env,
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
};

const PRODUCT: &str = "codeagent";
const SERVER: &str = "codeagent-server";
const LEGACY_CORE: &str = "codeagent-core";

#[derive(Clone, Copy)]
enum ExecutableLayout {
    Native,
    Installed,
}

impl ReleaseInstall {
    pub(super) fn version_executable(&self, build: &Build) -> io::Result<Option<PathBuf>> {
        self.completed_executable(build, ExecutableLayout::Installed)
    }

    pub(super) fn native_executable(&self, build: &Build) -> io::Result<Option<PathBuf>> {
        self.completed_executable(build, ExecutableLayout::Native)
    }

    pub(super) fn resolve(&self, registered: bool) -> io::Result<PathBuf> {
        let layout = if registered {
            ExecutableLayout::Native
        } else {
            ExecutableLayout::Installed
        };
        for name in ["current.json", "previous.json"] {
            if let Some(pointer) = self.version_pointer(name)?
                && let Some(binary) = self.completed_executable(&pointer.build, layout)?
            {
                return Ok(binary);
            }
        }
        if registered {
            return Err(invalid(
                "registered service has no complete current release",
            ));
        }
        let bin = self.root.join("bin");
        if local_directory(&bin)?
            && let Some(binary) = local_executable(&bin, &[SERVER, LEGACY_CORE, PRODUCT])?
        {
            return Ok(binary);
        }
        executable_on_path().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no complete CodeAgent executable in the installation or on PATH",
            )
        })
    }

    fn completed_executable(
        &self,
        build: &Build,
        layout: ExecutableLayout,
    ) -> io::Result<Option<PathBuf>> {
        build.validate_installed()?;
        let versions = self.root.join("versions");
        let target = self.version_dir(build);
        let bin = target.join("bin");
        for directory in [
            versions.as_path(),
            target.parent().expect("version has a version directory"),
            &target,
            &bin,
        ] {
            if !local_directory(directory)? {
                return Ok(None);
            }
        }
        let marker = target.join(MARKER);
        let Some(metadata) = local_metadata(&marker)? else {
            return Ok(None);
        };
        if !metadata.is_file() {
            return Err(invalid("invalid release marker"));
        }
        if metadata.len() != 2 || strict_read(&marker, 2)? != b"ok" {
            return Ok(None);
        }

        if super::archive::has_desktop_entry(&target, build)? {
            let tui = bin.join("tui");
            if !local_directory(&tui)? || local_executable(&tui, &["codeagent-tui"])?.is_none() {
                return Ok(None);
            }
            return local_executable(&bin, &[PRODUCT]);
        }
        if let Some(server) = local_executable(&bin, &[SERVER])? {
            return Ok(Some(server));
        }
        if matches!(layout, ExecutableLayout::Native) {
            return Ok(None);
        }
        // The native ZIP manifest names codeagent-server. The old installed layout has no
        // such manifest and can legitimately have only codeagent-core.
        match fs::symlink_metadata(target.join("release.json")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                local_executable(&bin, &[LEGACY_CORE])
            }
            Err(error) => Err(error),
            Ok(_) => Ok(None),
        }
    }
}

fn executable_name(stem: &str) -> String {
    format!("{stem}{}", env::consts::EXE_SUFFIX)
}

fn local_executable(bin: &Path, names: &[&str]) -> io::Result<Option<PathBuf>> {
    for name in names {
        let path = bin.join(executable_name(name));
        if let Some(metadata) = local_metadata(&path)? {
            if !metadata.is_file() {
                return Err(invalid("invalid release executable"));
            }
            if is_executable(&metadata) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

pub(super) fn local_directory(path: &Path) -> io::Result<bool> {
    match local_metadata(path)? {
        Some(metadata) if metadata.is_dir() => Ok(true),
        Some(_) => Err(invalid("invalid release executable directory")),
        None => Ok(false),
    }
}

pub(super) fn local_metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !is_link(&metadata) => Ok(Some(metadata)),
        Ok(_) => Err(invalid("release path contains a link or reparse point")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(not(windows))]
fn is_link(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn is_link(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(unix)]
fn is_executable(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;

    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &Metadata) -> bool {
    true
}

fn executable_on_path() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    let names = [
        executable_name(SERVER),
        executable_name(LEGACY_CORE),
        executable_name(PRODUCT),
    ];
    for directory in env::split_paths(&path) {
        let directory = if directory.as_os_str().is_empty() {
            env::current_dir().ok()
        } else {
            std::path::absolute(directory).ok()
        };
        if let Some(directory) = directory {
            for name in &names {
                let candidate = directory.join(name);
                if fs::metadata(&candidate)
                    .is_ok_and(|metadata| metadata.is_file() && is_executable(&metadata))
                {
                    return Some(candidate);
                }
            }
        }
    }
    None
}
