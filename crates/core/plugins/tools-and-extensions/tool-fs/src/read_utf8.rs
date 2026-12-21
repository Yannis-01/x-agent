//! UTF-8 text Read with session-local file version observations.
use crate::file_workflow::{FileControl, ReadUtf8Options, expand, normalize, unc};
use crate::kia_files::{KIA_FILE_DENY_MESSAGE, KiaFileInterceptor};
use cordis_plugin_sdk::GenerationCancellation;
#[cfg(test)]
use fs_contracts::FsTextStream;
use fs_contracts::{FsError, FsErrorCode};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tool_execution_contracts::*;

mod notebook_view;

pub const READ_TOOL_NAME: &str = "Read";
const READ_DESCRIPTION: &str = "Read a UTF-8 text file from the local filesystem. \
Any path on the machine can be attempted; a non-existent file returns an error \
rather than failing silently.\n\
- By default, up to 2000 lines are read starting from the beginning of the file. \
An optional line offset and limit can be provided (especially handy for lengthy \
files), but omitting these parameters so that the entire file is read is \
generally recommended\n\
- Results are displayed in cat -n format (line number, then a tab), where line \
numbers start at 1\n\
- UTF-8 text and Jupyter notebooks (.ipynb) are supported. A notebook is \
returned as its cells with their outputs. Images and PDFs are not supported by \
this tool\n\
- A single response holds at most 256 KiB of text. A larger file is refused \
with an error; use offset and limit to read specific portions of it\n\
- The pages parameter is unavailable in this text-only assembly\n\
- Do NOT re-read a file you just edited to verify the change\n\
- Only files can be read, not directories. Use the Bash tool (`ls`) to inspect \
directories\n\
- When a file exists but is empty, a system reminder warning appears in place \
of file contents\n\
- Reading a file is required before Write may overwrite it or Edit may modify it. \
If the file has changed since it was read, read it again before editing";
pub const READ_BYTE_LIMIT: usize = 256 * 1024;
pub const READ_DEFAULT_LINES: u32 = 2000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file_path: String,
    offset: Option<Value>,
    limit: Option<Value>,
    pages: Option<String>,
}
fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(READ_TOOL_NAME).expect("constant name"),
        detail: detail.into(),
    }
}
fn positive(value: Option<&Value>, default: u32) -> Result<u32, ToolRuntimeError> {
    match value {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .or_else(|| {
                v.as_f64()
                    .filter(|n| *n >= 1.0 && *n <= f64::from(u32::MAX) && n.fract() == 0.0)
                    .map(|n| n as u32)
            })
            .ok_or_else(|| invalid("offset and limit must be positive integral u32 values")),
    }
}
fn parse(value: &Value) -> Result<(Input, u32, u32), ToolRuntimeError> {
    if ["offset", "limit", "pages"]
        .iter()
        .any(|k| value.get(k).is_some_and(Value::is_null))
    {
        return Err(invalid(
            "optional fields must have their declared type when present",
        ));
    }
    let input: Input = serde_json::from_value(value.clone())
        .map_err(|_| invalid("expected file_path and optional offset, limit, pages only"))?;
    if input.file_path.is_empty() || input.file_path.contains('\0') {
        return Err(invalid("file_path must be nonempty and NUL-free"));
    }
    let offset = positive(input.offset.as_ref(), 1)?;
    let limit = positive(input.limit.as_ref(), READ_DEFAULT_LINES)?;
    Ok((input, offset, limit))
}
pub(crate) fn rewrite(value: Value, options: &ReadUtf8Options) -> Result<Value, ToolRuntimeError> {
    let (input, offset, limit) = parse(&value)?;
    let path = expand(&input.file_path, &options.main_cwd, options.home.as_deref())
        .map_err(|_| invalid("path cannot be normalized as an absolute local path"))?;
    let path = path
        .to_str()
        .ok_or_else(|| invalid("normalized path is not UTF-8"))?;
    let mut effective = json!({"file_path":path,"offset":offset,"limit":limit});
    if let Some(pages) = input.pages {
        effective["pages"] = json!(pages);
    }
    Ok(effective)
}
pub(crate) async fn preflight(
    options: &ReadUtf8Options,
    kia: &Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    input: Arc<ToolPolicyInput>,
) -> Result<PreToolDecision, ToolRuntimeError> {
    let (args, _, _) = parse(input.effective_arguments())?;
    let path = Path::new(&args.file_path);
    let control = FileControl::new(
        input.origin().clone(),
        input.cancellation().clone(),
        owner,
        options.cancellation_poll,
    );
    if !control.kia(kia, &options.main_cwd, path).await? {
        return Ok(PreToolDecision::Deny {
            code: None,
            reason: KIA_FILE_DENY_MESSAGE.into(),
        });
    }
    if unc(path) {
        return Ok(PreToolDecision::Ask {
            reason: "Read requires approval for this network path".into(),
        });
    }
    Ok(PreToolDecision::Allow)
}
pub(crate) fn definition(
    options: Arc<ReadUtf8Options>,
    fs: crate::file_workflow::FileAccess,
    kia: Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
    policy: ToolPolicyId,
) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        ToolName::new(READ_TOOL_NAME)?,
        READ_DESCRIPTION,
        json!({"type":"object","additionalProperties":false,"required":["file_path"],"properties":{
            "file_path":{"type":"string","minLength":1},"offset":{"type":"number"},"limit":{"type":"number"},"pages":{"type":"string"}}}),
        capabilities, Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let (options, fs, kia, owner) = (options.clone(), fs.clone(), kia.clone(), owner.clone());
            Box::pin(async move { execute(&options, &fs, &kia, owner, execution).await })
        }), Arc::new(describe),
    )?.with_effect(ToolEffect::ReadOnly)
        .with_subject_path(Arc::new(|value| {
            value
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }))
        .with_required_rewrites(vec![rewrite])
        .with_required_before(vec![policy])
        .with_validate_input(Arc::new(|v| parse(v).map(|_| ()))))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    content: String,
    offset: u32,
    lines_read: u32,
    next_offset: u64,
    error: Option<String>,
}
fn raw(output: Output) -> Result<ToolBodyOutput, ToolRuntimeError> {
    serde_json::to_value(output)
        .map(|v| ToolBodyOutput::Produced(ToolRawOutput::new(v)))
        .map_err(|_| ToolRuntimeError::Execution {
            detail: "Read output serialization failed".into(),
        })
}
fn known(message: &str, offset: u32) -> Result<ToolBodyOutput, ToolRuntimeError> {
    raw(Output {
        content: message.into(),
        offset,
        lines_read: 0,
        next_offset: u64::from(offset),
        error: Some(message.into()),
    })
}
fn denied() -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: "Read target is denied by file preflight".into(),
        code: Some("file_access_denied".into()),
    }
}
/// The wording matches the reference implementation, so the model learns both
/// why the read was refused and how to proceed.
fn too_large_message(size: u64) -> String {
    format!(
        "File content ({} bytes, {}) exceeds maximum allowed size ({} bytes, {}). Use offset and limit parameters to read specific portions of the file, or search for specific content instead of reading the whole file.",
        size,
        human_size(size),
        READ_BYTE_LIMIT,
        human_size(READ_BYTE_LIMIT as u64)
    )
}
fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * KB;
    let bytes = bytes as f64;
    if bytes >= MB {
        format!("{:.2}MB", bytes / MB)
    } else if bytes >= KB {
        format!("{:.2}KB", bytes / KB)
    } else {
        format!("{bytes}B")
    }
}
/// The wording matches the reference implementation, which points the model at
/// jq for reading one part of a notebook at a time.
fn notebook_too_large_message(size: u64) -> String {
    format!(
        "Notebook content ({}, {}) exceeds maximum allowed size ({} bytes, {}). Use Bash with jq to read specific portions:\n  cat \"<notebook_path>\" | jq '.cells[:20]' # First 20 cells\n  cat \"<notebook_path>\" | jq '.cells[100:120]' # Cells 100-120\n  cat \"<notebook_path>\" | jq '.cells | length' # Count total cells\n  cat \"<notebook_path>\" | jq '.cells[] | select(.cell_type==\"code\") | .source' # All code sources",
        size,
        human_size(size),
        READ_BYTE_LIMIT,
        human_size(READ_BYTE_LIMIT as u64)
    )
}
async fn execute(
    options: &ReadUtf8Options,
    access: &crate::file_workflow::FileAccess,
    kia: &Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let (input, offset, limit) = parse(execution.prepared().effective_arguments())?;
    // Rewriting fills in default pagination, so whether the caller passed a
    // limit can only be read from the arguments as the model sent them.
    let limit_given = execution
        .prepared()
        .call()
        .arguments
        .get("limit")
        .is_some_and(|value| !value.is_null());
    let path = PathBuf::from(&input.file_path);
    let fs = &access.storage;
    let request = execution.prepared().context().request();
    let control = FileControl::new(
        ToolCallOrigin::from_context(request),
        ToolCancellationView::new(request.cancellation_token.clone()),
        owner,
        options.cancellation_poll,
    );
    // Recheck after all global policies, Ask and guards. KIA is deliberately
    // before even resolve/stat. Pass is never used as a permission grant.
    if !control.kia(kia, &options.main_cwd, &path).await? {
        return Ok(denied());
    }
    if input.pages.is_some() {
        return known("pages is unavailable in this UTF-8 text assembly", offset);
    }
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ["pdf", "png", "jpg", "jpeg", "gif", "webp"].contains(&extension.as_str()) {
        return known(
            "This format requires a later Read channel; UTF-8 text only is available",
            offset,
        );
    }
    let target = match control
        .run(fs.resolve(&path, None, control.signal()))
        .await?
    {
        Ok(t) => t,
        Err(e) => return fs_error(e, offset),
    };
    let physical =
        normalize(&fs.process_path(&target)).map_err(|_| ToolRuntimeError::Unavailable)?;
    if !control.kia(kia, &options.main_cwd, &physical).await? || (unc(&physical) && !unc(&path)) {
        return Ok(denied());
    }
    let page = async {
        let before = fs
            .stat(&target, control.signal())
            .await?
            .ok_or_else(|| FsError::new(FsErrorCode::NotFound, "file does not exist"))?;
        if extension == "ipynb" {
            let read = fs.read_text(&target, control.signal()).await?;
            let after = fs.stat(&target, control.signal()).await?;
            if after.is_none_or(|stat| stat.version != before.version) {
                return Err(FsError::new(
                    FsErrorCode::StaleVersion,
                    "file changed while being read",
                ));
            }
            // A file that is not a notebook is a known business result, not an
            // I/O failure; it is mapped to a message where the page result is handled.
            let (output, text) = notebook_view::notebook_view(&read.text)
                .map_err(|_| FsError::new(FsErrorCode::NotText, "not a notebook"))?;
            if output.content.len() > READ_BYTE_LIMIT {
                return Err(FsError::new(
                    FsErrorCode::TooLarge,
                    notebook_too_large_message(output.content.len() as u64),
                ));
            }
            return Ok((output, before.version, text));
        }
        // The size cap applies only when the whole file is requested. With a
        // limit the cap is not applied, so a large file can be read in parts.
        if !limit_given && before.size > READ_BYTE_LIMIT as u64 {
            return Err(FsError::new(
                FsErrorCode::TooLarge,
                too_large_message(before.size),
            ));
        }
        let stream = fs.stream_text(&target, control.signal()).await?;
        // Keep a bounded fingerprint only for complete reads. Partial reads retain
        // the file version without consuming the rest of an arbitrarily large stream.
        let mut text = (offset == 1).then(String::new);
        let stream = stream.inspect(|chunk| {
            if let (Some(observed), Ok(chunk)) = (&mut text, chunk) {
                if observed.len().saturating_add(chunk.len()) <= READ_BYTE_LIMIT {
                    observed.push_str(chunk);
                } else {
                    text = None;
                }
            }
        });
        let output = line_view(stream, offset, limit, !limit_given).await?;
        // A page of a file larger than the cap is not the whole file, so it
        // cannot stand as the content fingerprint for a later edit.
        if before.size > READ_BYTE_LIMIT as u64 {
            text = None;
        }
        let after = fs.stat(&target, control.signal()).await?;
        if after.is_none_or(|stat| stat.version != before.version) {
            return Err(FsError::new(
                FsErrorCode::StaleVersion,
                "file changed while being read",
            ));
        }
        Ok((output, before.version, text))
    };
    let (output, version, text) = match control.run(page).await? {
        Ok(output) => output,
        Err(error) => {
            if extension == "ipynb" && error.code == FsErrorCode::NotText {
                return known("File is not a valid Jupyter notebook", offset);
            }
            return fs_error(error, offset);
        }
    };
    // No tokenizer is installed in R0. Only the specified conservative coarse
    // fast path is claimed. Outside it, return a known business refusal, never
    // an invented precise token count or silently token-truncated output.
    let divisor = if ["json", "jsonl"].contains(&extension.as_str()) {
        2
    } else {
        4
    };
    let chars = output.content.chars().count().saturating_add(256);
    let estimate = chars.div_ceil(divisor);
    if estimate > options.max_output_tokens as usize / 4 {
        return known(
            "Read token budget cannot be verified without a tokenizer; use a smaller offset/limit segment",
            offset,
        );
    }
    access.observe(&control, &target, Some(version), text.as_deref());
    raw(output)
}
fn fs_error(error: fs_contracts::FsError, offset: u32) -> Result<ToolBodyOutput, ToolRuntimeError> {
    match error.code {
        FsErrorCode::Aborted => Err(ToolRuntimeError::Cancelled),
        FsErrorCode::Unavailable => Err(ToolRuntimeError::Unavailable),
        FsErrorCode::IoError => Err(ToolRuntimeError::Execution {
            detail: "Read filesystem operation did not complete with a known result".into(),
        }),
        code => known(
            match code {
                FsErrorCode::NotFound => "File does not exist",
                FsErrorCode::NotText => "File is not supported UTF-8 text",
                FsErrorCode::NotRegularFile => "Read requires a regular file",
                FsErrorCode::PermissionDenied => "Host permissions denied the read",
                FsErrorCode::TooLarge => return known(&error.message, offset),
                FsErrorCode::StaleVersion => "File changed while being read; retry Read",
                _ => "Filesystem rejected the read",
            },
            offset,
        ),
    }
}
async fn line_view(
    mut stream: impl futures_util::Stream<Item = Result<String, FsError>> + Unpin,
    offset: u32,
    limit: u32,
    cap_bytes: bool,
) -> Result<Output, FsError> {
    let mut output = Output {
        content: String::new(),
        offset,
        lines_read: 0,
        next_offset: u64::from(offset),
        error: None,
    };
    let start = u64::from(offset);
    let end = start.saturating_add(u64::from(limit));
    let mut bytes = 0usize;
    let mut line_number = 1u64;
    let mut total_lines = 0u64;
    let mut pending = String::new();
    while let Some(chunk) = stream.next().await {
        for piece in chunk?.split_inclusive('\n') {
            bytes = bytes.saturating_add(piece.len());
            // The stat size is checked before reading; this guards a file that
            // grows, or a stream whose stat size is unknown.
            if cap_bytes && bytes > READ_BYTE_LIMIT {
                return Err(FsError::new(
                    FsErrorCode::TooLarge,
                    too_large_message(bytes as u64),
                ));
            }
            total_lines += 1;
            // Once the requested page is full, stop without draining the rest.
            if line_number >= end {
                return Ok(output);
            }
            if line_number >= start && line_number < end {
                if pending.is_empty() {
                    pending = format!("{line_number}\t");
                }
                pending.push_str(piece);
                if piece.ends_with('\n') {
                    output.content.push_str(&pending);
                    pending.clear();
                    output.lines_read += 1;
                    output.next_offset = line_number + 1;
                }
            }
            if piece.ends_with('\n') {
                line_number += 1;
            }
        }
    }
    if !pending.is_empty() {
        output.content.push_str(&pending);
        output.lines_read += 1;
        // The last line has no trailing newline, so line_number still names it.
        output.next_offset = line_number + 1;
    }
    if output.content.is_empty() {
        output.content = if total_lines == 0 {
            "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>"
                .into()
        } else {
            format!(
                "<system-reminder>Warning: the file exists but is shorter than the provided offset ({offset}). The file has {total_lines} lines.</system-reminder>"
            )
        };
    }
    Ok(output)
}

#[cfg(test)]
#[path = "../tests/unit/read_utf8.rs"]
mod tests;

fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "Read descriptor received invalid raw output".into(),
        })?;
    Ok(ToolResult {
        content: output.content,
        structured: Some(
            json!({"kind":"text","offset":output.offset,"lines_read":output.lines_read,
            "next_offset":output.next_offset,"error":output.error}),
        ),
        truncated: false,
        is_error: output.error.is_some(),
    })
}
