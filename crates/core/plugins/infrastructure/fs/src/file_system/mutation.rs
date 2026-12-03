use super::{atomic, io_error, path, stat, text};
use core_contracts::CancellationToken;
use fs_contracts::{
    FsError, FsErrorCode, FsStat, FsTarget, FsWriteIntent, FsWriteOperation, FsWriteOutcome,
};
use std::{fs, io};

struct Existing {
    info: FsStat,
    permissions: fs::Permissions,
}

fn inspect(target: &FsTarget) -> Result<Option<Existing>, FsError> {
    let metadata = match fs::symlink_metadata(target.key().as_path()) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("stat", target.display_path(), error)),
    };
    if !metadata.is_file() {
        return Err(text::not_regular(target));
    }
    let info = stat(target)?.ok_or_else(stale)?;
    Ok(Some(Existing {
        info,
        permissions: metadata.permissions(),
    }))
}

fn check_intent(intent: &FsWriteIntent, current: Option<&FsStat>) -> Result<(), FsError> {
    match intent {
        FsWriteIntent::ReplaceIfVersion { version }
            if current.is_none_or(|file| &file.version != version) =>
        {
            Err(stale())
        }
        FsWriteIntent::CreateIfAbsent if current.is_some() => Err(already_present()),
        _ => Ok(()),
    }
}

pub(crate) fn write_text(
    target: &FsTarget,
    content: &str,
    intent: &FsWriteIntent,
    signal: &CancellationToken,
) -> Result<FsWriteOutcome, FsError> {
    if content.as_bytes().contains(&0) {
        return Err(FsError::new(
            FsErrorCode::NotText,
            format!("{} contains a NUL byte", target.display_path().display()),
        ));
    }
    path::check_identity(target)?;
    let existing = inspect(target)?;
    check_intent(intent, existing.as_ref().map(|file| &file.info))?;
    let version = atomic::publish(
        target,
        content.as_bytes(),
        existing.as_ref().map(|file| &file.permissions),
        matches!(intent, FsWriteIntent::CreateIfAbsent),
        signal,
        |parent| check_intent(intent, parent.stat(target)?.as_ref()),
    )?;
    Ok(FsWriteOutcome {
        operation: if existing.is_some() {
            FsWriteOperation::Update
        } else {
            FsWriteOperation::Create
        },
        version,
    })
}

pub(super) fn already_present() -> FsError {
    FsError::new(FsErrorCode::AlreadyExists, "target file already exists")
}

fn stale() -> FsError {
    FsError::new(FsErrorCode::StaleVersion, "file changed since it was read")
}
