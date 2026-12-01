use super::{atomic, io_error, path, stat, text};
use core_contracts::{
    CancellationToken,
    fs::{
        FsEditIntent, FsEditOutcome, FsError, FsErrorCode, FsLiteralEdit, FsStat, FsTarget,
        FsWriteIntent, FsWriteOperation, FsWriteOutcome,
    },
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

fn check_intent(intent: &FsWriteIntent, current: Option<&Existing>) -> Result<(), FsError> {
    match intent {
        FsWriteIntent::ReplaceIfVersion { version }
            if !current.is_some_and(|file| &file.info.version == version) =>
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
    diff_limit: usize,
    signal: &CancellationToken,
) -> Result<FsWriteOutcome, FsError> {
    require_text(content, target)?;
    path::check_identity(target)?;
    let existing = inspect(target)?;
    check_intent(intent, existing.as_ref())?;
    let before = if existing.is_some() && content.len() <= diff_limit {
        match text::read_text(target, diff_limit, signal) {
            Ok(read) => Some(normalize_lines(&read.text)),
            Err(error)
                if matches!(
                    error.code,
                    FsErrorCode::NotText | FsErrorCode::TooLarge | FsErrorCode::PermissionDenied
                ) =>
            {
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let version = atomic::publish(
        target,
        content.as_bytes(),
        existing.as_ref().map(|file| &file.permissions),
        matches!(intent, FsWriteIntent::CreateIfAbsent),
        signal,
        || check_intent(intent, inspect(target)?.as_ref()),
    )?;
    Ok(FsWriteOutcome {
        operation: if existing.is_some() {
            FsWriteOperation::Update
        } else {
            FsWriteOperation::Create
        },
        version,
        before,
        after: normalize_lines(content),
    })
}

pub(crate) fn edit_text(
    target: &FsTarget,
    edit: &FsLiteralEdit,
    intent: &FsEditIntent,
    limit: usize,
    signal: &CancellationToken,
) -> Result<FsEditOutcome, FsError> {
    require_text(&edit.new_string, target)?;
    path::check_identity(target)?;
    let existing = inspect(target)?.ok_or_else(|| match intent {
        FsEditIntent::ReplaceIfVersion { .. } => stale(),
        FsEditIntent::Unconditional => FsError::new(FsErrorCode::NotFound, "file does not exist"),
    })?;
    if let FsEditIntent::ReplaceIfVersion { version } = intent
        && &existing.info.version != version
    {
        return Err(stale());
    }

    let read = text::read_text(target, limit, signal)?;
    if read.version != existing.info.version {
        return Err(stale());
    }
    require_text(&read.text, target)?;
    let crlf = prefer_crlf(&read.text);
    let before = normalize_lines(&read.text);
    let after = literal_edit(&before, edit, limit)?;
    let restored = if crlf {
        let newlines = after.bytes().filter(|byte| *byte == b'\n').count();
        if newlines > limit - after.len() {
            return Err(text::too_large(limit));
        }
        after.replace('\n', "\r\n")
    } else {
        after.clone()
    };
    let version = atomic::publish(
        target,
        restored.as_bytes(),
        Some(&existing.permissions),
        false,
        signal,
        || {
            let current = inspect(target)?.ok_or_else(stale)?;
            if current.info.version != read.version {
                return Err(stale());
            }
            Ok(())
        },
    )?;
    Ok(FsEditOutcome {
        version,
        before,
        after,
    })
}

fn literal_edit(before: &str, edit: &FsLiteralEdit, limit: usize) -> Result<String, FsError> {
    let old = normalize_lines(&edit.old_string);
    if old.is_empty() {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            "old_string must be nonempty",
        ));
    }
    let matches = before.match_indices(&old).count();
    if matches == 0 {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            "old_string was not found",
        ));
    }
    if matches > 1 && !edit.replace_all {
        return Err(FsError::new(
            FsErrorCode::AmbiguousEdit,
            format!("old_string matched {matches} times"),
        ));
    }
    let new = normalize_lines(&edit.new_string);
    let remaining = before.len() - old.len() * matches;
    if new.len() > (limit - remaining) / matches {
        return Err(text::too_large(limit));
    }
    Ok(before.replace(&old, &new))
}

fn prefer_crlf(text: &str) -> bool {
    let sample = &text.as_bytes()[..text.len().min(4096)];
    let newlines = sample.iter().filter(|&&byte| byte == b'\n').count();
    let crlf = sample.windows(2).filter(|pair| *pair == b"\r\n").count();
    crlf * 2 > newlines
}

fn require_text(content: &str, target: &FsTarget) -> Result<(), FsError> {
    if content.as_bytes().contains(&0) {
        return Err(FsError::new(
            FsErrorCode::NotText,
            format!("{} contains binary data", target.display_path().display()),
        ));
    }
    Ok(())
}

pub(super) fn already_present() -> FsError {
    FsError::new(
        FsErrorCode::NotObserved,
        "cannot overwrite an existing file without reading it first",
    )
}

fn stale() -> FsError {
    FsError::new(FsErrorCode::StaleVersion, "file changed since it was read")
}

fn normalize_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
}
