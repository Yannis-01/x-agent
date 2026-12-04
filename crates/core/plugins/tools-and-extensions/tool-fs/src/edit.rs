//! R1 Edit: exact-string replacement on a version verified within this call.
//! The model never supplies a version token. This call reads the current text
//! and version, verifies the match against that text, then publishes with
//! ReplaceIfVersion so the canonical provider rejects any intervening change.
//! This is not a session-level "model has seen" baseline: a caller editing from
//! stale context must still provide an old_string that matches the real file.
use crate::file_workflow::{FileControl, WriteOptions, expand, normalize, unc};
use crate::kia_files::{KIA_FILE_DENY_MESSAGE, KiaFileInterceptor};
use cordis_plugin_sdk::GenerationCancellation;
use fs_contracts::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tool_execution_contracts::*;

pub const EDIT_TOOL_NAME: &str = "Edit";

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
fn parse(value: &Value, options: &WriteOptions) -> Result<Input, ToolRuntimeError> {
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
    if input.new_string.len() > options.max_content_bytes {
        return Err(invalid("new_string exceeds the trusted byte limit"));
    }
    Ok(input)
}
/// Freezes the normalized path and LF-normalized strings before any policy,
/// approval, guard or body so every phase assesses the same effective value.
pub(crate) fn rewrite(value: Value, options: &WriteOptions) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value, options)?;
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
pub(crate) fn validate_effective(
    value: &Value,
    options: &WriteOptions,
) -> Result<(), ToolRuntimeError> {
    let input = parse(value, options)?;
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
    let args = parse(input.effective_arguments(), options)?;
    let path = Path::new(&args.file_path);
    let control = FileControl::new(
        input.origin().clone(),
        input.cancellation().clone(),
        owner,
        options.cancellation_poll,
    );
    if !control.kia(kia, &options.main_cwd, path).await? {
        return Ok(PreToolDecision::Deny {
            reason: KIA_FILE_DENY_MESSAGE.into(),
        });
    }
    if !options.grants.allows(path) {
        return Ok(PreToolDecision::Deny {
            reason: "Edit path is outside explicit write grants or is denied".into(),
        });
    }
    if unc(path) {
        return Ok(PreToolDecision::Ask {
            reason: "Edit requires approval for this explicitly granted network path".into(),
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
    fs: Arc<FileSystemService>,
    kia: Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
    policy: ToolPolicyId,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let (guard_options, guard_kia, guard_owner) = (options.clone(), kia.clone(), owner.clone());
    let validate_options = options.clone();
    Ok(ToolDefinition::new(
        ToolName::new(EDIT_TOOL_NAME)?,
        "Replace exact text in an existing UTF-8 file. file_path, old_string and new_string are required; replace_all defaults to false. old_string must match exactly once unless replace_all is true. LF line endings are used. The file is re-read and version-checked at publication; a concurrent change is rejected rather than merged.",
        json!({"type":"object","additionalProperties":false,"required":["file_path","old_string","new_string"],"properties":{
            "file_path":{"type":"string","minLength":1},
            "old_string":{"type":"string","minLength":1},
            "new_string":{"type":"string"},
            "replace_all":{"type":"boolean"}}}),
        capabilities,
        None,
        Arc::new(move |execution| {
            let (options, fs, kia, owner) = (options.clone(), fs.clone(), kia.clone(), owner.clone());
            Box::pin(async move { execute(&options, &fs, &kia, owner, execution).await })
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
    .with_validate_input(Arc::new(move |value| validate_effective(value, &validate_options)))
    .with_guard(Arc::new(move |input| {
        let (options, kia, owner) = (guard_options.clone(), guard_kia.clone(), guard_owner.clone());
        Box::pin(async move {
            Ok(match preflight(&options, &kia, owner, input).await? {
                PreToolDecision::Deny { reason } => ToolGuardDecision::Deny { reason },
                PreToolDecision::Allow | PreToolDecision::Ask { .. } => ToolGuardDecision::Allow,
            })
        })
    })))
}

async fn execute(
    options: &WriteOptions,
    fs: &FileSystemService,
    kia: &Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments(), options)?;
    let path = Path::new(&input.file_path);
    let request = execution.prepared().context().request();
    let control = FileControl::new(
        ToolCallOrigin::from_context(request),
        ToolCancellationView::new(request.cancellation_token.clone()),
        owner,
        options.cancellation_poll,
    );
    if !control.kia(kia, &options.main_cwd, path).await? || !options.grants.allows(path) {
        return Ok(denied());
    }
    let target = match control
        .run(fs.resolve(path, None, control.signal()))
        .await?
    {
        Ok(target) => target,
        Err(error) => return fs_error(error),
    };
    let physical = normalize(target.key().as_path()).map_err(|_| ToolRuntimeError::Unavailable)?;
    if !control.kia(kia, &options.main_cwd, &physical).await?
        || !options.grants.allows(&physical)
        || (unc(&physical) && !unc(path))
    {
        return Ok(denied());
    }
    let read = match control.run(fs.read_text(&target, control.signal())).await? {
        Ok(read) => read,
        Err(error) => return fs_error(error),
    };
    let (updated, replacements) = match apply(
        &read.text,
        &input.old_string,
        &input.new_string,
        input.replace_all,
    ) {
        Ok(result) => result,
        Err(message) => return known(message),
    };
    if updated.len() > options.max_content_bytes {
        return known("Edited content exceeds the trusted byte limit");
    }
    let outcome = match control
        .settle_write(fs.write_text(
            &target,
            &updated,
            FsWriteIntent::ReplaceIfVersion {
                version: read.version,
            },
            control.signal(),
        ))
        .await?
    {
        Ok(outcome) => outcome,
        Err(error) => return fs_error(error),
    };
    if outcome.operation != FsWriteOperation::Update {
        return Err(ToolRuntimeError::Execution {
            detail: "filesystem returned an unexpected edit receipt".into(),
        });
    }
    let (before, after, truncated) = preview(&read.text, &updated, options.max_preview_bytes);
    raw(Output {
        diff: Some(Diff {
            path: input.file_path,
            before,
            after,
            create: false,
        }),
        committed: true,
        replacements,
        version_known: outcome.version.is_some(),
        truncated,
        error: None,
    })
}
pub(crate) fn apply(
    text: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<(String, usize), &'static str> {
    let count = text.matches(old).count();
    if count == 0 {
        return Err("old_string was not found in the current file");
    }
    if count > 1 && !replace_all {
        return Err(
            "old_string matches more than once; provide a longer unique string or set replace_all",
        );
    }
    if !replace_all && count == 1 {
        return Ok((text.replacen(old, new, 1), 1));
    }
    let mut result = String::with_capacity(text.len() + new.len() * count);
    let mut rest = text;
    for _ in 0..count {
        let index = rest.find(old).expect("counted match");
        result.push_str(&rest[..index]);
        result.push_str(new);
        rest = &rest[index + old.len()..];
    }
    result.push_str(rest);
    Ok((result, count))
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
