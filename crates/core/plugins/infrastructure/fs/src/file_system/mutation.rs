use super::{atomic, check_cancelled, io_error, path, stat, text};
use core_contracts::CancellationToken;
use fs_contracts::{
    FsDeleteOutcome, FsEditOutcome, FsEditRequest, FsEntryType, FsError, FsErrorCode,
    FsMoveOutcome, FsMoveSourceStatus, FsMutationGuard, FsPatchHunk, FsStat, FsTarget, FsVersion,
    FsWriteIntent, FsWriteOperation, FsWriteOutcome,
};
use std::{fs, io};

mod changes;

struct Existing {
    info: FsStat,
    permissions: fs::Permissions,
}

pub(crate) struct MoveRequest {
    pub(crate) source_guard: FsMutationGuard,
    pub(crate) destination_intent: FsWriteIntent,
    // Defer a budget error until both endpoints have passed their version checks.
    pub(crate) hunks: Result<Option<Vec<FsPatchHunk>>, FsError>,
}

fn inspect(target: &FsTarget) -> Result<Option<Existing>, FsError> {
    path::check_identity(target)?;
    let (info, permissions) = match path::stat_with_permissions(target.key().as_path()) {
        Ok(entry) => entry,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("stat", target.display_path(), error)),
    };
    if info.kind != FsEntryType::File {
        return Err(text::not_regular(target));
    }
    Ok(Some(Existing { info, permissions }))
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

fn destination_file(
    target: &FsTarget,
    intent: &FsWriteIntent,
) -> Result<Option<Existing>, FsError> {
    let existing = match intent {
        FsWriteIntent::ReplaceIfVersion { .. } => {
            inspect(target).map_err(path::stale_if_missing)?
        }
        _ => inspect(target)?,
    };
    check_intent(intent, existing.as_ref().map(|file| &file.info))?;
    Ok(existing)
}

fn require(target: &FsTarget, guard: &FsMutationGuard) -> Result<Existing, FsError> {
    let file = inspect(target)
        .map_err(path::stale_if_missing)?
        .ok_or_else(stale)?;
    if let FsMutationGuard::IfVersion(expected) = guard
        && expected != &file.info.version
    {
        return Err(stale());
    }
    Ok(file)
}

fn regular_text(
    target: &FsTarget,
    file: &Existing,
    limit: usize,
    signal: &CancellationToken,
) -> Result<String, FsError> {
    let read = text::read_text(target, limit, signal).map_err(path::stale_if_missing)?;
    if read.version != file.info.version {
        return Err(stale());
    }
    check_text(&read.text)?;
    Ok(read.text)
}

fn check_text(content: &str) -> Result<(), FsError> {
    if content.as_bytes().contains(&0) {
        return Err(FsError::new(
            FsErrorCode::NotText,
            "content contains a NUL byte",
        ));
    }
    Ok(())
}

fn basis(
    target: &FsTarget,
    existing: Option<&Existing>,
    limit: usize,
    signal: &CancellationToken,
) -> Result<Option<String>, FsError> {
    let Some(file) = existing.filter(|file| file.info.size < limit as u64) else {
        return Ok(None);
    };
    // The optional diff basis does not require read permission to write or delete.
    match regular_text(target, file, limit - 1, signal) {
        Ok(raw) => Ok(Some(changes::lf(&raw))),
        Err(error) if matches!(error.code, FsErrorCode::Aborted | FsErrorCode::StaleVersion) => {
            Err(error)
        }
        Err(_) => Ok(None),
    }
}

fn verify(
    target: &FsTarget,
    parent: &path::ParentDir,
    previous: Option<&Existing>,
    intent: &FsWriteIntent,
) -> Result<(), FsError> {
    let current = parent.stat(target)?;
    check_intent(intent, current.as_ref())?;
    if current.as_ref().map(|file| &file.version) != previous.map(|file| &file.info.version) {
        return Err(stale());
    }
    Ok(())
}

pub(crate) fn write_text(
    target: &FsTarget,
    content: String,
    intent: &FsWriteIntent,
    diff_limit: usize,
    signal: &CancellationToken,
) -> Result<FsWriteOutcome, FsError> {
    check_text(&content)?;
    let existing = destination_file(target, intent)?;
    let before = if content.len() < diff_limit {
        basis(target, existing.as_ref(), diff_limit, signal)?
    } else {
        None
    };
    let version = atomic::publish(
        target,
        content.as_bytes(),
        existing.as_ref().map(|f| &f.permissions),
        existing.is_none(),
        signal,
        |parent| verify(target, parent, existing.as_ref(), intent),
    )?;
    Ok(FsWriteOutcome {
        operation: if existing.is_some() {
            FsWriteOperation::Update
        } else {
            FsWriteOperation::Create
        },
        version,
        before,
        after: changes::lf_owned(content),
    })
}

pub(crate) fn edit_text(
    target: &FsTarget,
    edit: Result<FsEditRequest, FsError>,
    guard: &FsMutationGuard,
    limit: usize,
    signal: &CancellationToken,
) -> Result<FsEditOutcome, FsError> {
    rewrite(target, guard, limit, signal, edit, |raw, edit| {
        changes::edit(raw, &edit, limit)
    })
}

pub(crate) fn patch_text(
    target: &FsTarget,
    hunks: Result<Vec<FsPatchHunk>, FsError>,
    guard: &FsMutationGuard,
    limit: usize,
    signal: &CancellationToken,
) -> Result<FsEditOutcome, FsError> {
    rewrite(target, guard, limit, signal, hunks, |raw, hunks| {
        Ok((changes::patch(raw, &hunks, limit)?, hunks.len()))
    })
}

fn rewrite<T>(
    target: &FsTarget,
    guard: &FsMutationGuard,
    limit: usize,
    signal: &CancellationToken,
    request: Result<T, FsError>,
    change: impl FnOnce(&str, T) -> Result<(String, usize), FsError>,
) -> Result<FsEditOutcome, FsError> {
    let file = require(target, guard)?;
    let request = request?;
    let raw = regular_text(target, &file, limit, signal)?;
    let (updated, replacements) = change(&raw, request)?;
    check_text(&updated)?;
    let before = changes::lf(&raw);
    let after = changes::lf(&updated);
    let version = atomic::publish(
        target,
        updated.as_bytes(),
        Some(&file.permissions),
        false,
        signal,
        |parent| verify(target, parent, Some(&file), &FsWriteIntent::Unconditional),
    )?;
    Ok(FsEditOutcome {
        version,
        before,
        after,
        replacements,
    })
}

fn remove_observed(
    target: &FsTarget,
    version: &FsVersion,
    signal: Option<&CancellationToken>,
) -> Result<(), FsError> {
    let parent = path::ParentDir::open_existing(target).map_err(path::stale_if_missing)?;
    parent.remove_if_version(target, version, || {
        path::check_identity(target).map_err(path::stale_if_missing)?;
        signal.map_or(Ok(()), check_cancelled)
    })
}

pub(crate) fn delete_file(
    target: &FsTarget,
    guard: &FsMutationGuard,
    diff_limit: usize,
    signal: &CancellationToken,
) -> Result<FsDeleteOutcome, FsError> {
    let file = require(target, guard)?;
    let before = basis(target, Some(&file), diff_limit, signal)?;
    remove_observed(target, &file.info.version, Some(signal))?;
    Ok(FsDeleteOutcome { before })
}

pub(crate) fn move_file(
    source: &FsTarget,
    destination: &FsTarget,
    options: MoveRequest,
    limit: usize,
    diff_limit: usize,
    signal: &CancellationToken,
) -> Result<FsMoveOutcome, FsError> {
    let file = require(source, &options.source_guard)?;
    let existing = destination_file(destination, &options.destination_intent)?;
    let hunks = options.hunks?;
    let raw = regular_text(source, &file, limit, signal)?;
    let source_before = (raw.len() < diff_limit).then(|| changes::lf(&raw));
    let updated = match &hunks {
        Some(hunks) => changes::patch(&raw, hunks, limit)?,
        None => raw,
    };
    check_text(&updated)?;
    let before = if updated.len() < diff_limit {
        basis(destination, existing.as_ref(), diff_limit, signal)?
    } else {
        None
    };
    let after = changes::lf(&updated);
    let version = atomic::publish(
        destination,
        updated.as_bytes(),
        Some(&file.permissions),
        existing.is_none(),
        signal,
        |parent| {
            path::check_identity(source).map_err(path::stale_if_missing)?;
            if stat(source)?.as_ref().map(|s| &s.version) != Some(&file.info.version) {
                return Err(stale());
            }
            verify(
                destination,
                parent,
                existing.as_ref(),
                &options.destination_intent,
            )
        },
    )?;
    let destination = FsWriteOutcome {
        operation: if existing.is_some() {
            FsWriteOperation::Update
        } else {
            FsWriteOperation::Create
        },
        before,
        after,
        version,
    };
    Ok(finish_move(
        source,
        &file.info.version,
        destination,
        source_before,
    ))
}

fn finish_move(
    source: &FsTarget,
    expected: &FsVersion,
    destination: FsWriteOutcome,
    source_before: Option<String>,
) -> FsMoveOutcome {
    // The destination is already committed. Report source failures alongside its receipt.
    let source_status = match remove_observed(source, expected, None) {
        Ok(()) => FsMoveSourceStatus::Deleted,
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "Filesystem move committed the destination but could not remove the source",
            );
            tracing::warn!(
                target: "codeagent_observability",
                op = "move_file",
                outcome = "destination_committed_source_retained",
                code = error.code.as_str(),
                "Filesystem move committed the destination but could not remove the source"
            );
            FsMoveSourceStatus::RemovalFailed {
                code: error.code,
                message: error.message,
            }
        }
    };
    FsMoveOutcome {
        source_before,
        destination,
        source_status,
    }
}

pub(super) fn already_present() -> FsError {
    FsError::new(FsErrorCode::AlreadyExists, "target file already exists")
}

fn stale() -> FsError {
    FsError::new(FsErrorCode::StaleVersion, "file changed since it was read")
}

#[cfg(test)]
#[path = "../../tests/unit/file_system/mutation.rs"]
mod tests;
