//! Version-guarded literal replacement. The provider matches and commits under its target lock.
use crate::file_workflow::{FileControl, WriteOptions, expand, normalize, unc};
use crate::kia_files::{KIA_FILE_DENY_MESSAGE, KiaFileInterceptor};
use cordis_plugin_sdk::GenerationCancellation;
use fs_contracts::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tool_execution_contracts::*;

pub const EDIT_TOOL_NAME: &str = "Edit";
const EDIT_DESCRIPTION: &str = "Perform exact string replacements in an existing file.\n\
The Read tool must have been used on this file in the current session before \
editing. This tool fails otherwise.\n\
- file_path, old_string and new_string are required; replace_all defaults to false\n\
- When editing text from Read output, preserve the exact indentation (tabs/spaces) \
as it appears AFTER the line number prefix (line number, then a tab). No part of \
the line number prefix should ever appear in old_string or new_string\n\
- The edit will FAIL if old_string is not unique in the file. Make it unique by \
providing more surrounding context, or set replace_all to replace every occurrence \
of old_string\n\
- LF line endings are used. The file is re-read and version-checked at \
publication; a concurrent change is rejected rather than merged";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}
fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(EDIT_TOOL_NAME).expect("constant tool name"),
        detail: detail.into(),
    }
}
fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid("expected file_path, old_string, new_string and optional replace_all only")
    })?;
    if input.file_path.is_empty() || input.file_path.contains('\0') {
        return Err(invalid("file_path must be nonempty and NUL-free"));
    }
    if input.old_string.is_empty() {
        return Err(invalid("old_string must be nonempty"));
    }
    if input.old_string.contains('\0') || input.new_string.contains('\0') {
        return Err(invalid("old_string and new_string must be NUL-free"));
    }
    Ok(input)
}
/// Freezes the normalized path and LF-normalized strings before any policy,
/// approval, guard or body so every phase assesses the same effective value.
pub(crate) fn rewrite(value: Value, options: &WriteOptions) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value)?;
    let path = expand(&input.file_path, &options.main_cwd, options.home.as_deref())
        .map_err(|_| invalid("path cannot be normalized as an absolute local path"))?
        .to_str()
        .ok_or_else(|| invalid("normalized path is not UTF-8"))?
        .to_owned();
    let lf = |s: String| s.replace("\r\n", "\n").replace('\r', "\n");
    let mut effective = json!({
        "file_path": path,
        "old_string": lf(input.old_string),
        "new_string": lf(input.new_string),
    });
    if input.replace_all {
        effective["replace_all"] = json!(true);
    }
    Ok(effective)
}
pub(crate) fn validate_effective(value: &Value) -> Result<(), ToolRuntimeError> {
    let input = parse(value)?;
    let path = normalize(Path::new(&input.file_path))
        .map_err(|_| invalid("effective file_path must be normalized and absolute"))?;
    if path.to_str() != Some(input.file_path.as_str())
        || input.old_string.contains('\r')
        || input.new_string.contains('\r')
    {
        return Err(invalid(
            "effective Edit input must retain its normalized path and LF text",
        ));
    }
    Ok(())
}
pub(crate) async fn preflight(
    options: &WriteOptions,
    kia: &Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    input: Arc<ToolPolicyInput>,
) -> Result<PreToolDecision, ToolRuntimeError> {
    let args = parse(input.effective_arguments())?;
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
            reason: "Edit requires approval for this network path".into(),
        });
    }
    Ok(PreToolDecision::Allow)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Diff {
    path: String,
    before: String,
    after: String,
    create: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    diff: Option<Diff>,
    committed: bool,
    replacements: usize,
    version_known: bool,
    truncated: bool,
    error: Option<String>,
}
fn raw(output: Output) -> Result<ToolBodyOutput, ToolRuntimeError> {
    serde_json::to_value(output)
        .map(|value| ToolBodyOutput::Produced(ToolRawOutput::new(value)))
        .map_err(|_| ToolRuntimeError::Execution {
            detail: "Edit output serialization failed".into(),
        })
}
fn known(message: &str) -> Result<ToolBodyOutput, ToolRuntimeError> {
    raw(Output {
        diff: None,
        committed: false,
        replacements: 0,
        version_known: false,
        truncated: false,
        error: Some(message.into()),
    })
}
fn denied() -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: "Edit target is denied by file preflight".into(),
        code: Some("file_access_denied".into()),
    }
}
pub(crate) fn definition(
    options: Arc<WriteOptions>,
    fs: crate::file_workflow::FileAccess,
    kia: Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    require_read: bool,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
    policy: ToolPolicyId,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let (guard_options, guard_kia, guard_owner) = (options.clone(), kia.clone(), owner.clone());
    Ok(ToolDefinition::new(
        ToolName::new(EDIT_TOOL_NAME)?,
        EDIT_DESCRIPTION,
        json!({"type":"object","additionalProperties":false,"required":["file_path","old_string","new_string"],"properties":{
            "file_path":{"type":"string","minLength":1},
            "old_string":{"type":"string","minLength":1},
            "new_string":{"type":"string"},
            "replace_all":{"type":"boolean"}}}),
        capabilities,
        None,
        Arc::new(move |execution| {
            let (options, fs, kia, owner) = (options.clone(), fs.clone(), kia.clone(), owner.clone());
            Box::pin(async move { execute(&options, &fs, &kia, owner, require_read, execution).await })
        }),
        Arc::new(describe),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_subject_path(Arc::new(|value| {
        value
            .get("file_path")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }))
    .with_required_rewrites(vec![rewrite])
    .with_required_before(vec![policy])
    .with_validate_input(Arc::new(|value| validate_effective(value)))
    .with_guard(Arc::new(move |input| {
        let (options, kia, owner) = (guard_options.clone(), guard_kia.clone(), guard_owner.clone());
        Box::pin(async move {
            Ok(match preflight(&options, &kia, owner, input).await? {
                PreToolDecision::Deny { reason, .. } => ToolGuardDecision::Deny { reason },
                // Guard 不能表达推迟；此时按拒绝处理，避免审批后继续执行。
                PreToolDecision::Deferred { reason } => ToolGuardDecision::Deny {
                    reason: format!("tool deferred: {reason}"),
                },
                PreToolDecision::Allow | PreToolDecision::Ask { .. } => ToolGuardDecision::Allow,
            })
        })
    })))
}

async fn execute(
    options: &WriteOptions,
    access: &crate::file_workflow::FileAccess,
    kia: &Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    require_read: bool,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let path = Path::new(&input.file_path);
    let fs = &access.storage;
    let request = execution.prepared().context().request();
    let control = FileControl::new(
        ToolCallOrigin::from_context(request),
        ToolCancellationView::new(request.cancellation_token.clone()),
        owner,
        options.cancellation_poll,
    );
    if !control.kia(kia, &options.main_cwd, path).await? {
        return Ok(denied());
    }
    let target = match control
        .run(fs.resolve(path, None, control.signal()))
        .await?
    {
        Ok(target) => target,
        Err(error) => return fs_error(error),
    };
    let physical =
        normalize(&fs.process_path(&target)).map_err(|_| ToolRuntimeError::Unavailable)?;
    if !control.kia(kia, &options.main_cwd, &physical).await? || (unc(&physical) && !unc(path)) {
        return Ok(denied());
    }
    let reported_path = target.display_path().to_string_lossy().into_owned();
    // 修改已有文件前，同一会话必须读过它。
    if require_read && !access.retained(&control, &target) {
        return known(
            "File has not been read in this session; use the Read tool on it before editing it",
        );
    }
    let guard = match control.run(access.expected(&target, &control)).await? {
        Ok(Some(stat)) => FsMutationGuard::IfVersion(stat.version),
        Ok(None) => return known("File does not exist; Edit requires an existing file"),
        Err(error) => return fs_error(error),
    };
    let edit = FsEditRequest {
        old_string: input.old_string,
        new_string: input.new_string,
        replace_all: input.replace_all,
    };
    let outcome = match control
        .settle_write(fs.edit_text(&target, &edit, guard, control.signal()))
        .await?
    {
        Ok(outcome) => outcome,
        Err(error) => return fs_error(error),
    };
    // Edit only replaces content of an existing file, so the operation is
    // always a change. The file is already committed; a report the Runtime
    // cannot accept must not fail a call the model would then retry.
    access.observe(
        &control,
        &target,
        outcome.version.clone(),
        Some(&outcome.after),
    );
    let _ = execution.report_file_edit(ToolFileEdit::Changed {
        path: reported_path,
    });
    let (before, after, truncated) =
        preview(&outcome.before, &outcome.after, options.max_preview_bytes);
    raw(Output {
        diff: Some(Diff {
            path: input.file_path,
            before,
            after,
            create: false,
        }),
        committed: true,
        replacements: outcome.replacements,
        version_known: outcome.version.is_some(),
        truncated,
        error: None,
    })
}
fn preview(before: &str, after: &str, limit: usize) -> (String, String, bool) {
    let cut = |s: &str| {
        let mut end = s.len().min(limit);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        (s[..end].to_owned(), end < s.len())
    };
    let (b, bt) = cut(before);
    let (a, at) = cut(after);
    (b, a, bt || at)
}
fn fs_error(error: FsError) -> Result<ToolBodyOutput, ToolRuntimeError> {
    match error.code {
        FsErrorCode::Aborted => Err(ToolRuntimeError::Cancelled),
        FsErrorCode::Unavailable => Err(ToolRuntimeError::Unavailable),
        FsErrorCode::IoError => Err(ToolRuntimeError::Execution {
            detail: "Edit filesystem operation did not complete with a known result".into(),
        }),
        FsErrorCode::NotFound => known("File does not exist; Edit requires an existing file"),
        FsErrorCode::NotRegularFile => known("Edit requires an existing regular-file target"),
        FsErrorCode::NotText => known("Edit requires supported UTF-8 text"),
        FsErrorCode::TooLarge => {
            known("File exceeds the provider text limit for this Edit assembly")
        }
        FsErrorCode::PermissionDenied => known("Host permissions denied the edit"),
        FsErrorCode::StaleVersion => {
            known("File changed after it was read; the edit was refused, re-read and retry")
        }
        FsErrorCode::EditNotFound => known("old_string was not found in the current file"),
        FsErrorCode::AmbiguousEdit => known(
            "old_string matches more than once; provide a longer unique string or set replace_all",
        ),
        FsErrorCode::NotDirectory => known("A path component is not a directory"),
        FsErrorCode::PatchMismatch | FsErrorCode::SameTarget => Err(ToolRuntimeError::Execution {
            detail: "Filesystem returned an unexpected error for a literal edit".into(),
        }),
        FsErrorCode::AlreadyExists => {
            known("Edit target changed unexpectedly; nothing was written")
        }
    }
}
fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "Edit descriptor received invalid raw output".into(),
        })?;
    let content = match (&output.error, &output.diff) {
        (Some(error), _) => error.clone(),
        (None, Some(diff)) => format!(
            "Edited {} ({} replacement{})\n--- before\n{}\n--- after\n{}",
            diff.path,
            output.replacements,
            if output.replacements == 1 { "" } else { "s" },
            diff.before,
            diff.after,
        ),
        _ => {
            return Err(ToolRuntimeError::Execution {
                detail: "Edit descriptor received no result".into(),
            });
        }
    };
    Ok(ToolResult {
        content,
        structured: Some(serde_json::to_value(&output).map_err(|_| {
            ToolRuntimeError::Execution {
                detail: "Edit descriptor serialization failed".into(),
            }
        })?),
        truncated: output.truncated,
        is_error: output.error.is_some(),
    })
}
