//! Atomic creation and conditional replacement. The model never supplies version tokens.
use crate::file_workflow::{FileControl, WriteOptions, expand, normalize, unc};
use crate::kia_files::{KIA_FILE_DENY_MESSAGE, KiaFileInterceptor};
use cordis_plugin_sdk::GenerationCancellation;
use fs_contracts::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tool_execution_contracts::*;

pub const WRITE_TOOL_NAME: &str = "Write";
const WRITE_DESCRIPTION: &str = "Create a new file or completely overwrite an \
existing one.\n\
- Relative paths use the trusted working directory; new text uses LF line endings\n\
- By default this tool creates absent targets and rejects existing files\n\
- Before overwriting an existing file, it must be read with the Read tool in the \
current session. Pass overwrite=true to replace it; this fails otherwise\n\
- Overwrite re-reads the file version and replaces the file only if the version is \
unchanged at publication and the file still matches what the session read; a \
concurrent change is rejected and the file must be read again before retrying\n\
- For modifications to existing files, prefer the Edit tool. It transmits only the \
diff. Write is for creating new files or performing complete rewrites where the \
entire content is replaced";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file_path: String,
    content: String,
    #[serde(default)]
    overwrite: bool,
}
fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(WRITE_TOOL_NAME).expect("constant tool name"),
        detail: detail.into(),
    }
}
fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid("expected file_path and content strings plus optional boolean overwrite only")
    })?;
    if input.file_path.is_empty() || input.file_path.contains('\0') {
        return Err(invalid("file_path must be nonempty and NUL-free"));
    }
    if input.content.contains('\0') {
        return Err(invalid("content must be NUL-free text"));
    }
    Ok(input)
}
pub(crate) fn rewrite(value: Value, options: &WriteOptions) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value)?;
    let path = expand(&input.file_path, &options.main_cwd, options.home.as_deref())
        .map_err(|_| invalid("path cannot be normalized as an absolute local path"))?;
    let path = path
        .to_str()
        .ok_or_else(|| invalid("normalized path is not UTF-8"))?;
    // Both branches emit UTF-8/LF. Conversion and the explicit overwrite
    // flag are frozen before policy/approval, so the assessed value is the
    // one actually published.
    let content = input.content.replace("\r\n", "\n").replace('\r', "\n");
    let mut effective = json!({"file_path":path,"content":content});
    if input.overwrite {
        effective["overwrite"] = json!(true);
    }
    Ok(effective)
}
fn validate_effective(value: &Value) -> Result<(), ToolRuntimeError> {
    let input = parse(value)?;
    let path = normalize(Path::new(&input.file_path))
        .map_err(|_| invalid("effective file_path must be normalized and absolute"))?;
    if path.to_str() != Some(input.file_path.as_str())
        || input.content.contains('\r')
        || value.get("overwrite").is_some_and(|v| *v != json!(true))
    {
        return Err(invalid(
            "effective Write input must retain its normalized path, LF text and explicit overwrite",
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
            reason: "Write requires approval for this network path".into(),
        });
    }
    Ok(PreToolDecision::Allow)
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
        ToolName::new(WRITE_TOOL_NAME)?,
        WRITE_DESCRIPTION,
        json!({"type":"object","additionalProperties":false,"required":["file_path","content"],"properties":{
            "file_path":{"type":"string","minLength":1},"content":{"type":"string"},
            "overwrite":{"type":"boolean"}}}),
        capabilities,
        None, // Mutating calls remain Exclusive; no readonly/parallel assertion.
        Arc::new(move |execution| {
            let (options, fs, kia, owner) = (options.clone(), fs.clone(), kia.clone(), owner.clone());
            Box::pin(async move { execute(&options, &fs, &kia, owner, require_read, execution).await })
        }),
        Arc::new(describe),
    )?.with_required_rewrites(vec![rewrite]).with_required_before(vec![policy])
        .with_effect(ToolEffect::Mutating)
        .with_subject_path(Arc::new(|value| {
            value
                .get("file_path")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }))
        .with_validate_input(Arc::new(|value| validate_effective(value)))
        .with_guard(Arc::new(move |input| {
            let (options, kia, owner) = (guard_options.clone(), guard_kia.clone(), guard_owner.clone());
            Box::pin(async move {
                // The mandatory before already declared any network Ask. This
                // post-approval guard can only restrict that same frozen call.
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Diff {
    path: String,
    before: Option<String>,
    after: String,
    create: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    diff: Option<Diff>,
    committed: bool,
    created: bool,
    version_known: bool,
    truncated: bool,
    error: Option<String>,
}
fn raw(output: Output) -> Result<ToolBodyOutput, ToolRuntimeError> {
    serde_json::to_value(output)
        .map(|value| ToolBodyOutput::Produced(ToolRawOutput::new(value)))
        .map_err(|_| ToolRuntimeError::Execution {
            detail: "Write output serialization failed".into(),
        })
}
fn known(message: &str) -> Result<ToolBodyOutput, ToolRuntimeError> {
    raw(Output {
        diff: None,
        committed: false,
        created: false,
        version_known: false,
        truncated: false,
        error: Some(message.into()),
    })
}
fn denied() -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: "Write target is denied by file preflight".into(),
        code: Some("file_access_denied".into()),
    }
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
    // KIA and logical permission still precede even resolve/stat. No existence
    // check grants overwrite rights, and a pass never authorizes the target.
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
    // 覆盖已有文件前，同一会话必须读过它；新建文件不受限制。
    if input.overwrite && require_read && !access.retained(&control, &target) {
        return known(
            "File has not been read in this session; use the Read tool on it before overwriting it",
        );
    }
    let intent = if input.overwrite {
        match control.run(access.expected(&target, &control)).await? {
            Ok(Some(stat)) => FsWriteIntent::ReplaceIfVersion {
                version: stat.version,
            },
            Ok(None) => return known("File does not exist; overwrite requires an existing file"),
            Err(error) => return fs_error(error),
        }
    } else {
        FsWriteIntent::CreateIfAbsent
    };
    let outcome = match control
        .settle_write(fs.write_text(&target, &input.content, intent, control.signal()))
        .await?
    {
        Ok(outcome) => outcome,
        Err(error) => return fs_error(error),
    };
    let expected = if input.overwrite {
        FsWriteOperation::Update
    } else {
        FsWriteOperation::Create
    };
    if outcome.operation != expected {
        return Err(ToolRuntimeError::Execution {
            detail: "filesystem returned an unexpected mutation receipt".into(),
        });
    }
    // The file is already committed. A report the Runtime cannot accept must
    // not turn a successful write into a failure the model would retry.
    let report = if outcome.operation == FsWriteOperation::Create {
        ToolFileEdit::Created {
            path: reported_path,
        }
    } else {
        ToolFileEdit::Changed {
            path: reported_path,
        }
    };
    access.observe(
        &control,
        &target,
        outcome.version.clone(),
        Some(&outcome.after),
    );
    let _ = execution.report_file_edit(report);
    let cut = |s: &str| {
        let mut end = s.len().min(options.max_preview_bytes);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        (s[..end].to_owned(), end < s.len())
    };
    let (before, before_truncated) = match outcome.before.as_deref() {
        Some(text) => {
            let (prefix, truncated) = cut(text);
            (Some(prefix), truncated)
        }
        None => (None, input.overwrite),
    };
    let (after, after_truncated) = cut(&outcome.after);
    raw(Output {
        diff: Some(Diff {
            path: input.file_path,
            before,
            after,
            create: !input.overwrite,
        }),
        committed: true,
        created: !input.overwrite,
        version_known: outcome.version.is_some(),
        truncated: before_truncated || after_truncated,
        error: None,
    })
}
fn fs_error(error: FsError) -> Result<ToolBodyOutput, ToolRuntimeError> {
    match error.code {
        FsErrorCode::Aborted => Err(ToolRuntimeError::Cancelled),
        FsErrorCode::Unavailable => Err(ToolRuntimeError::Unavailable),
        FsErrorCode::IoError => Err(ToolRuntimeError::Execution {
            detail: "Write filesystem operation did not complete with a known result".into(),
        }),
        FsErrorCode::AlreadyExists => known(
            "File already exists; read the file and set overwrite=true to conditionally replace it",
        ),
        FsErrorCode::NotRegularFile => known("Write requires a regular-file target"),
        FsErrorCode::NotFound => known("The write target could not be resolved"),
        FsErrorCode::NotText => known("Write requires supported UTF-8 text"),
        FsErrorCode::TooLarge => known("File is too large to process"),
        FsErrorCode::NotDirectory => known("A path component is not a directory"),
        FsErrorCode::EditNotFound
        | FsErrorCode::AmbiguousEdit
        | FsErrorCode::PatchMismatch
        | FsErrorCode::SameTarget => Err(ToolRuntimeError::Execution {
            detail: "Filesystem returned an unexpected error for a write".into(),
        }),
        FsErrorCode::PermissionDenied => known("Host permissions denied the write"),
        FsErrorCode::StaleVersion => {
            known("Write target identity changed; the write was refused, re-read and retry")
        }
    }
}
fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "Write descriptor received invalid raw output".into(),
        })?;
    let content = match (&output.error, &output.diff) {
        (Some(error), _) => error.clone(),
        (None, Some(diff)) => format!(
            "{} {}\n{}",
            if diff.create { "Created" } else { "Updated" },
            diff.path,
            diff.after
        ),
        _ => {
            return Err(ToolRuntimeError::Execution {
                detail: "Write descriptor received no result".into(),
            });
        }
    };
    Ok(ToolResult {
        content,
        structured: Some(serde_json::to_value(&output).map_err(|_| {
            ToolRuntimeError::Execution {
                detail: "Write descriptor serialization failed".into(),
            }
        })?),
        truncated: output.truncated,
        is_error: output.error.is_some(),
    })
}
