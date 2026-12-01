use super::{atomic, io_error, path, stat, text};
use core_contracts::{
    CancellationToken,
    fs::{
        FsEditIntent, FsEditOutcome, FsError, FsErrorCode, FsLineRange, FsLiteralEdit, FsReadState,
        FsStat, FsTarget, FsWriteIntent, FsWriteOperation, FsWriteOutcome,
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

fn check_intent(intent: &FsWriteIntent, current: Option<&FsStat>) -> Result<(), FsError> {
    match intent {
        FsWriteIntent::ReplaceIfVersion { version }
            if !current.is_some_and(|file| &file.version == version) =>
        {
            Err(stale())
        }
        FsWriteIntent::CreateIfAbsent if current.is_some() => Err(already_present()),
        _ => Ok(()),
    }
}

/// Derives the intent of a model-driven write from the owner's read record.
///
/// No record means the file must be absent (`CreateIfAbsent`); a record whose
/// version no longer matches is stale; a partial view only admits a `touched`
/// range inside the read range.
pub(crate) fn derive_intent(
    target: &FsTarget,
    existing: Option<&FsStat>,
    state: Option<&FsReadState>,
    touched: Option<FsLineRange>,
) -> Result<FsWriteIntent, FsError> {
    let Some(state) = state else {
        return match existing {
            Some(_) => Err(not_read(target)),
            None => Ok(FsWriteIntent::CreateIfAbsent),
        };
    };
    let Some(existing) = existing else {
        return Err(stale());
    };
    if existing.version != state.version {
        return Err(stale());
    }
    if let Some(read) = state.range
        && !touched.is_some_and(|touched| read.contains(touched))
    {
        return Err(not_read(target));
    }
    Ok(FsWriteIntent::ReplaceIfVersion {
        version: state.version.clone(),
    })
}

fn not_read(target: &FsTarget) -> FsError {
    FsError::new(
        FsErrorCode::NotObserved,
        format!(
            "{} must be read in this session before it is written",
            target.display_path().display()
        ),
    )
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
    check_intent(intent, existing.as_ref().map(|file| &file.info))?;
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
        |parent| check_intent(intent, parent.stat(target)?.as_ref()),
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
    let restored = literal_edit(&read.text, edit, limit)?;
    let version = atomic::publish(
        target,
        restored.as_bytes(),
        Some(&existing.permissions),
        false,
        signal,
        |parent| {
            let current = parent.stat(target)?.ok_or_else(stale)?;
            if current.version != read.version {
                return Err(stale());
            }
            Ok(())
        },
    )?;
    Ok(FsEditOutcome {
        version,
        before: normalize_lines(&read.text),
        after: normalize_lines(&restored),
    })
}

/// Replace every matched region in the original text so the bytes outside the
/// matches, including their line endings, are kept as they were.
fn literal_edit(original: &str, edit: &FsLiteralEdit, limit: usize) -> Result<String, FsError> {
    let normalized = normalize_lines(original);
    let old = normalize_lines(&edit.old_string);
    if old.is_empty() {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            "old_string must be nonempty",
        ));
    }
    let matches: Vec<(usize, usize)> = normalized
        .match_indices(&old)
        .map(|(start, matched)| (start, start + matched.len()))
        .collect();
    if matches.is_empty() {
        return Err(FsError::new(
            FsErrorCode::EditNotFound,
            "old_string was not found",
        ));
    }
    if matches.len() > 1 && !edit.replace_all {
        return Err(FsError::new(
            FsErrorCode::AmbiguousEdit,
            format!("old_string matched {} times", matches.len()),
        ));
    }
    let new = normalize_lines(&edit.new_string);
    // Inserted text follows the file's dominant style instead of the caller's.
    let inserted = if prefer_crlf(original) {
        new.replace('\n', "\r\n")
    } else {
        new
    };
    let spans: Vec<[usize; 2]> = original_offsets(
        original,
        matches
            .iter()
            .flat_map(|(start, end)| [*start, *end])
            .collect(),
    )
    .as_chunks::<2>()
    .0
    .to_vec();
    let removed: usize = spans.iter().map(|[start, end]| end - start).sum();
    if original.len() - removed + inserted.len() * spans.len() > limit {
        return Err(text::too_large(limit));
    }

    let mut bytes = original.as_bytes().to_vec();
    for [start, end] in spans.iter().rev() {
        bytes.splice(*start..*end, inserted.bytes());
    }
    Ok(String::from_utf8(bytes).expect("match boundaries fall on UTF-8 character boundaries"))
}

/// Translate byte offsets in the normalized text into byte offsets in the original.
fn original_offsets(original: &str, mut boundaries: Vec<usize>) -> Vec<usize> {
    boundaries.sort_unstable();
    let mut result = Vec::with_capacity(boundaries.len());
    let (mut original_index, mut normalized_index) = (0, 0);
    for boundary in boundaries {
        while normalized_index < boundary {
            let piece = &original[original_index..];
            if piece.starts_with("\r\n") {
                original_index += 2;
                normalized_index += 1;
            } else {
                let width = piece
                    .chars()
                    .next()
                    .expect("index is on a boundary")
                    .len_utf8();
                original_index += width;
                normalized_index += width;
            }
        }
        result.push(original_index);
    }
    result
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
