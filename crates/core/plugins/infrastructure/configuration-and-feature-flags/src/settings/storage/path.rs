use configuration_and_feature_flags_contracts::settings::SettingsError;
use std::{
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
};

/// The authorized directory and normalized physical identity are fixed when binding a workspace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileTarget {
    root: PathBuf,
    requested: PathBuf,
    physical: PathBuf,
}

impl FileTarget {
    pub fn resolve(root: &Path, path: &Path) -> Result<Self, SettingsError> {
        if !root.is_absolute() {
            return Err(invalid("settings root must be absolute"));
        }
        let requested = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        for p in [root, requested.as_path()] {
            if p.components()
                .any(|part| matches!(part, Component::ParentDir))
            {
                return Err(invalid("parent traversal in settings location"));
            }
            #[cfg(windows)]
            for part in p.components() {
                if let Component::Normal(name) = part {
                    let value = name.to_string_lossy();
                    if value.contains(':') || value.ends_with(['.', ' ']) || value.contains('\0') {
                        return Err(invalid("ambiguous Windows settings path"));
                    }
                }
            }
        }
        let physical = bound_path(root, &requested)?;
        Ok(Self {
            root: root.into(),
            requested,
            physical,
        })
    }
    pub fn path(&self) -> &Path {
        &self.physical
    }
    pub(in crate::settings) fn is_in_directory(&self, dir: &Path) -> bool {
        canonical_if_missing(dir).is_ok_and(|root| self.parent() == root)
    }
    pub(in crate::settings) fn matches_path(&self, path: &Path) -> bool {
        canonical_if_missing(path).is_ok_and(|file| self.path() == file)
    }
    /// A generated sibling must never replace another file through a symlink.
    pub(in crate::settings) fn generated(root: &Path, name: &str) -> Result<Self, SettingsError> {
        let target = Self::resolve(root, Path::new(name))?;
        if target.path() != canonical_if_missing(root)?.join(name) {
            return Err(invalid("generated settings file points to another path"));
        }
        Ok(target)
    }
    pub(super) fn name(&self) -> &OsStr {
        self.physical.file_name().expect("validated filename")
    }
    pub(super) fn parent(&self) -> &Path {
        self.physical.parent().expect("validated parent")
    }
    pub(super) fn recheck(&self) -> Result<(), SettingsError> {
        if bound_path(&self.root, &self.requested)? != self.physical {
            return Err(invalid("settings path was redirected after binding"));
        }
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> SettingsError {
    SettingsError::InvalidTarget(message.into())
}

fn bound_path(root: &Path, requested: &Path) -> Result<PathBuf, SettingsError> {
    let root = canonical_if_missing(root)?;
    let resolved = canonical_if_missing(requested)?;
    if !resolved.starts_with(&root) || resolved == root || resolved.file_name().is_none() {
        return Err(invalid("settings file outside authorized directory"));
    }
    Ok(resolved)
}

// Canonicalize the nearest existing ancestor and retain the missing components.
// A dangling symlink or a non-directory component is an error rather than an absent source.
fn canonical_if_missing(path: &Path) -> Result<PathBuf, SettingsError> {
    let mut remainder = Vec::new();
    let mut ancestor = path;
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(ancestor)
                    .map_err(|e| invalid(format!("{}: {e}", ancestor.display())))?;
                for name in remainder.into_iter().rev() {
                    resolved.push(name);
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                remainder.push(
                    ancestor
                        .file_name()
                        .ok_or_else(|| invalid("no existing settings root"))?,
                );
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| invalid("no settings root"))?;
            }
            Err(e) => return Err(invalid(format!("{}: {e}", ancestor.display()))),
        }
    }
}
