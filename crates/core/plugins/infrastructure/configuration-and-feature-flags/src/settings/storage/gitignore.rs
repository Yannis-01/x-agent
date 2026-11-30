use super::{FileTarget, acquire, io_error, load, platform::Directory, publish};
use core_contracts::settings::SettingsError;
use std::{path::Path, time::Duration};

/// Preserve unrelated bytes and existing line endings in existing rules.
pub fn ensure_gitignore(root: &Path) -> Result<(), SettingsError> {
    let target = FileTarget::resolve(root, Path::new(".gitignore"))?;
    let expected = std::fs::canonicalize(root)
        .map_err(|e| io_error(root, e))?
        .join(".gitignore");
    if target.path() != expected {
        return Err(SettingsError::InvalidTarget(
            ".gitignore points to another file".into(),
        ));
    }
    let dir = Directory::open(target.parent(), false).map_err(|e| io_error(target.path(), e))?;
    let _lock = acquire(&dir, target.name(), Duration::from_secs(5))
        .map_err(|e| io_error(target.path(), e))?;
    target.recheck()?;
    let raw = load(&dir, target.name()).map_err(|e| io_error(target.path(), e))?;
    let mut data = raw.as_ref().map(|r| r.bytes.clone()).unwrap_or_default();
    let rule = b".cac/settings.local.json";
    if data.split(|b| *b == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line.strip_prefix(b"/").unwrap_or(line) == rule
    }) {
        return Ok(());
    }
    let newline = if data.windows(2).any(|s| s == b"\r\n") {
        b"\r\n".as_slice()
    } else {
        b"\n".as_slice()
    };
    if !data.is_empty() && !data.ends_with(b"\n") {
        data.extend(newline);
    }
    data.extend(rule);
    data.extend(newline);
    target.recheck()?;
    let current = load(&dir, target.name()).map_err(|e| io_error(target.path(), e))?;
    if current.as_ref().map(|r| &r.bytes) != raw.as_ref().map(|r| &r.bytes) {
        return Err(SettingsError::SourceBusy(
            ".gitignore changed before saving the local settings rule".into(),
        ));
    }
    if let Some(r) = &current {
        if r.file
            .metadata()
            .map_err(|e| io_error(target.path(), e))?
            .permissions()
            .readonly()
        {
            return Err(io_error(
                target.path(),
                std::io::ErrorKind::PermissionDenied.into(),
            ));
        }
        dir.open_edit(target.name())
            .map_err(|e| io_error(target.path(), e))?;
    }
    publish::replace(
        &dir,
        target.name(),
        current.as_ref().map(|r| &r.file),
        &data,
    )
    .map_err(|e| match e {
        publish::Failure::Before(e) | publish::Failure::Atomic(e) => io_error(target.path(), e),
        publish::Failure::After(stage) => {
            SettingsError::Storage(format!(".gitignore outcome unconfirmed at {stage}"))
        }
    })
}
