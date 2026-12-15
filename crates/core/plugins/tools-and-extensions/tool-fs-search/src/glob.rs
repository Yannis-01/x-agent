//! Filename search semantics; preparation freezes the effective base/pattern.
//! The body produces raw paths; this tool's descriptor owns their presentation.
//! Directory queries emit descendant files. An explicit file root is rejected
//! when the engine returns that root itself, since rg skips its glob filters.
use crate::search::{self, SearchProcess};
use cordis_plugin_sdk::GenerationCancellation;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use subprocess_contracts::{CapturedStream, SubprocessEnvironment, SubprocessExecutorService};
use tool_execution_contracts::*;

pub const GLOB_TOOL_NAME: &str = "Glob";
pub const GLOB_RESULT_LIMIT: usize = 100;
pub const GLOB_DESCRIPTION: &str = "Fast file-pattern matcher that works with any codebase size.\n\
    - Supports glob expressions such as \"**/*.js\" or \"src/**/*.ts\"\n\
    - Up to 100 matched paths are returned, oldest modified first, with an explicit truncation flag\n\
    - Use this tool when files need to be located by name pattern\n\
    - The optional path narrows the search; it defaults to the trusted working directory";
/// Immutable trusted assembly. Deny globs remain anchored to `cwd` when model
/// path/pattern selects a different base. Heavy-directory globs apply anywhere
/// in the queried tree. Positive patterns cannot override these exclusions.
#[derive(Clone, Debug)]
pub struct GlobOptions {
    /// Trusted executable path/name, resolved solely through Subprocess.
    pub program: OsString,
    /// Absolute trusted working directory and anchor of rooted deny patterns.
    pub cwd: PathBuf,
    /// Explicit subprocess environment overrides; model arguments cannot set it.
    pub env: SubprocessEnvironment,
    /// Include hidden paths. Disabling requires a complete visibility query.
    pub hidden: bool,
    /// Skip ignore rules. Disabling requires a complete visibility query.
    pub no_ignore: bool,
    /// Explicit platform choice (normally false on Windows, true elsewhere).
    pub follow: bool,
    /// Query-wide negative patterns, normally the six specified heavy dirs.
    pub heavy_directory_globs: Vec<String>,
    /// Negative patterns scoped to cwd, never re-anchored by a model path.
    pub deny_globs: Vec<String>,
    /// One total budget shared by both queries, capped by the caller deadline.
    pub timeout: Duration,
    /// Native provider grace; timeout still waits for its resource receipt.
    pub termination_grace: Duration,
    /// Per-stream retained tail bound. Insufficient complete paths fail closed.
    pub max_output_bytes: NonZeroUsize,
}
impl GlobOptions {
    pub(crate) fn validate(&self) -> Result<(), ToolRuntimeError> {
        if self.program.is_empty()
            || self.program.as_encoded_bytes().contains(&0)
            || !self.cwd.is_absolute()
            || self.cwd.to_str().is_none()
            || self.cwd.as_os_str().as_encoded_bytes().contains(&0)
            || absolute(&self.cwd, &self.cwd).is_err()
            || self.timeout.is_zero()
            || self.termination_grace.is_zero()
            || Instant::now().checked_add(self.timeout).is_none()
            || Instant::now().checked_add(self.termination_grace).is_none()
            || self
                .heavy_directory_globs
                .iter()
                .chain(&self.deny_globs)
                .any(|glob| glob.is_empty() || glob.starts_with('!') || glob.contains('\0'))
        {
            return Err(ToolRuntimeError::InvalidDefinition { detail: "Glob requires an absolute UTF-8 cwd, engine, finite positive durations and positive exclusion patterns".into() });
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: Option<String>,
}
fn invalid(detail: impl Into<String>) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(GLOB_TOOL_NAME).expect("constant tool name"),
        detail: detail.into(),
    }
}
fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    if value.get("path").is_some_and(Value::is_null) {
        return Err(invalid("path must be a string when provided"));
    }
    let input: Input = serde_json::from_value(value.clone())
        .map_err(|_| invalid("expected pattern:string and optional path:string only"))?;
    if input.pattern.is_empty()
        || input.pattern.contains('\0')
        || input.pattern.starts_with('!')
        || input
            .path
            .as_ref()
            .is_some_and(|path| path.is_empty() || path.contains('\0'))
    {
        return Err(invalid(
            "pattern and provided path must be nonempty, contain no NUL; pattern must be a positive glob",
        ));
    }
    Ok(input)
}
fn absolute(base: &Path, path: &Path) -> Result<PathBuf, ToolRuntimeError> {
    if path.has_root() && !path.is_absolute() {
        return Err(invalid("path must have an unambiguous absolute root"));
    }
    #[cfg(windows)]
    if matches!(path.components().next(), Some(Component::Prefix(_))) && !path.is_absolute() {
        return Err(invalid("drive-relative paths are ambiguous"));
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            #[cfg(windows)]
            Component::Prefix(prefix) => {
                use std::path::Prefix;
                match prefix.kind() {
                    Prefix::VerbatimDisk(drive) => {
                        normalized.push(format!("{}:\\", char::from(drive)))
                    }
                    Prefix::VerbatimUNC(server, share) => normalized.push(format!(
                        "\\\\{}\\{}\\",
                        server
                            .to_str()
                            .ok_or_else(|| invalid("UNC server is not UTF-8"))?,
                        share
                            .to_str()
                            .ok_or_else(|| invalid("UNC share is not UTF-8"))?
                    )),
                    Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
                        return Err(invalid("device namespaces are not filesystem search roots"));
                    }
                    _ => normalized.push(prefix.as_os_str()),
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            part => normalized.push(part.as_os_str()),
        }
    }
    if !normalized.is_absolute() {
        return Err(invalid("search base must be absolute"));
    }
    Ok(normalized)
}
pub(crate) fn prepare(value: Value, options: &GlobOptions) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value)?;
    let mut base = absolute(
        &options.cwd,
        Path::new(input.path.as_deref().unwrap_or(".")),
    )?;
    let pattern_path = Path::new(&input.pattern);
    let mut pattern = input.pattern.clone();
    if pattern_path.is_absolute() {
        let parts = pattern_path.components().collect::<Vec<_>>();
        let split = parts
            .iter()
            .position(|part| {
                matches!(part, Component::Normal(_))
                    && part
                        .as_os_str()
                        .to_string_lossy()
                        .contains(['*', '?', '[', '{'])
            })
            .or_else(|| matches!(parts.last(), Some(Component::Normal(_))).then(|| parts.len() - 1))
            .ok_or_else(|| invalid("absolute pattern requires a file pattern"))?;
        base = parts[..split].iter().map(|part| part.as_os_str()).collect();
        base = absolute(&options.cwd, &base)?;
        pattern = parts[split..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if pattern.is_empty() {
            return Err(invalid("absolute pattern requires a file pattern"));
        }
    } else if pattern_path.has_root() {
        return Err(invalid("pattern has an ambiguous root"));
    }
    #[cfg(windows)]
    if matches!(pattern_path.components().next(), Some(Component::Prefix(_)))
        && !pattern_path.is_absolute()
    {
        return Err(invalid("drive-relative patterns are ambiguous"));
    }
    #[cfg(windows)]
    {
        pattern = pattern.replace('\\', "/");
    }
    while let Some(rest) = pattern.strip_prefix("./") {
        pattern = rest.to_owned();
    }
    Ok(json!({"pattern":pattern,"path":base.to_str().ok_or_else(|| invalid("base is not UTF-8"))?}))
}
pub(crate) fn definition(
    options: Arc<GlobOptions>,
    subprocess: Arc<SubprocessExecutorService>,
    generation: GenerationCancellation,
    rewrite: ToolInputRewriteRegistration,
) -> Result<ToolDefinition, ToolRuntimeError> {
    Ok(ToolDefinition::new(
        ToolName::new(GLOB_TOOL_NAME)?,
        GLOB_DESCRIPTION,
        json!({"type":"object","properties":{"pattern":{"type":"string","minLength":1},"path":{"type":"string","minLength":1}},"required":["pattern"],"additionalProperties":false}),
        vec![], Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let (mut options, subprocess, generation) = (options.clone(), subprocess.clone(), generation.clone());
            let origin = tool_execution_contracts::ToolCallOrigin::from_context(execution.prepared().context().request());
            if let Some(path) = crate::plugin::workspace_path(&origin) {
                Arc::make_mut(&mut options).cwd = path.to_owned();
            }
            Box::pin(async move { execute(&options, &subprocess, &generation, &execution).await })
        }),
        Arc::new(describe_output),
    )?.with_effect(ToolEffect::ReadOnly)
        .with_subject_path(Arc::new(|value| {
            value
                .get("path")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        }))
        .with_required_rewrites(vec![rewrite])
        .with_validate_input(Arc::new(|value| parse(value).map(|_| ()))))
}
async fn execute(
    options: &GlobOptions,
    subprocess: &SubprocessExecutorService,
    generation: &GenerationCancellation,
    execution: &ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let cwd = PathBuf::from(
        input
            .path
            .ok_or_else(|| invalid("prepared path is missing"))?,
    );
    if !cwd.is_absolute() {
        return Err(invalid("prepared path must be absolute"));
    }
    let deadline = Instant::now()
        .checked_add(options.timeout)
        .ok_or_else(|| ToolRuntimeError::Execution {
            detail: "Glob timeout cannot be represented".into(),
        })?
        .min(execution.prepared().context().request().deadline);
    let outcome = query(
        options,
        subprocess,
        generation,
        execution,
        cwd.clone(),
        Some(&input.pattern),
        deadline,
    )
    .await?;
    let mut paths = decode(&outcome, &cwd)?;
    if !paths.is_empty() && (!options.hidden || !options.no_ignore) {
        if outcome.truncated {
            return Err(ToolRuntimeError::Execution {
                detail: "Glob matching output is incomplete for visibility verification".into(),
            });
        }
        // Positive rg --glob overrides hidden/ignore. A second, complete native
        // enumeration without that whitelist supplies the eligible set. Both
        // observations share deadline, root, deny, follow and caller signals;
        // they do not claim a transactional filesystem snapshot.
        let visible = query(
            options,
            subprocess,
            generation,
            execution,
            cwd.clone(),
            None,
            deadline,
        )
        .await?;
        if visible.truncated {
            return Err(ToolRuntimeError::Execution {
                detail: "Glob visibility enumeration exceeds its capture limit".into(),
            });
        }
        let visible = decode(&visible, &cwd)?
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        paths.retain(|path| visible.contains(path));
    }
    if outcome.truncated && paths.len() < GLOB_RESULT_LIMIT {
        return Err(ToolRuntimeError::Execution {
            detail: "Glob output capture is too small to retain 100 complete oldest paths".into(),
        });
    }
    let truncated = outcome.truncated || paths.len() > GLOB_RESULT_LIMIT;
    paths.truncate(GLOB_RESULT_LIMIT);
    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
        json!({"paths": paths, "truncated": truncated}),
    )))
}
fn describe_output(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Output {
        paths: Vec<String>,
        truncated: bool,
    }
    let Output { paths, truncated } =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "invalid raw Glob output".into(),
        })?;
    if paths.len() > GLOB_RESULT_LIMIT || paths.iter().any(|path| path.is_empty() || path == ".") {
        return Err(ToolRuntimeError::Execution {
            detail: "invalid raw Glob paths".into(),
        });
    }
    let content = if paths.is_empty() {
        "No files found".to_owned()
    } else {
        let mut text = paths
            .iter()
            .map(|path| serde_json::to_string(path).expect("string serialization"))
            .collect::<Vec<_>>()
            .join("\n");
        if truncated {
            text.push_str("\nResults truncated: more files are available.");
        }
        text
    };
    Ok(ToolResult {
        content,
        structured: Some(raw.value().clone()),
        truncated,
        is_error: false,
    })
}
fn common_base(left: &Path, right: &Path) -> PathBuf {
    let common: PathBuf = left
        .components()
        .zip(right.components())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.as_os_str())
        .collect();
    if common.is_absolute() {
        common
    } else {
        right.ancestors().last().expect("absolute root").to_owned()
    }
}
fn literal_prefix(path: &Path) -> Result<String, ToolRuntimeError> {
    path.components()
        .map(|part| {
            let text = part
                .as_os_str()
                .to_str()
                .ok_or_else(|| invalid("engine root is not UTF-8"))?;
            Ok(text
                .chars()
                .map(|ch| match ch {
                    '*' => "[*]".into(),
                    '?' => "[?]".into(),
                    '[' => "[[]".into(),
                    ']' => "[]]".into(),
                    '{' => "[{]".into(),
                    '}' => "[}]".into(),
                    '\\' => "\\\\".into(),
                    ch => ch.to_string(),
                })
                .collect::<String>())
        })
        .collect::<Result<Vec<_>, ToolRuntimeError>>()
        .map(|parts| parts.join("/"))
}
fn scoped_glob(prefix: &str, pattern: &str) -> String {
    if prefix.is_empty() {
        return pattern.to_owned();
    }
    if let Some(rooted) = pattern.strip_prefix('/') {
        format!("{prefix}/{rooted}")
    } else if pattern.contains('/') {
        format!("{prefix}/{pattern}")
    } else {
        format!("{prefix}/**/{pattern}")
    }
}
async fn query(
    options: &GlobOptions,
    subprocess: &SubprocessExecutorService,
    generation: &GenerationCancellation,
    execution: &ToolExecution,
    cwd: PathBuf,
    pattern: Option<&str>,
    deadline: Instant,
) -> Result<CapturedStream, ToolRuntimeError> {
    let trusted = absolute(&options.cwd, &options.cwd)?;
    let process_cwd = common_base(&trusted, &cwd);
    let query_prefix = literal_prefix(
        cwd.strip_prefix(&process_cwd)
            .map_err(|_| invalid("query root cannot be bound"))?,
    )?;
    // Capture retains tails. Descending mtime puts the oldest files at that
    // tail; reverse complete NUL records before selecting the first 100.
    let mut args: Vec<OsString> = [
        "--no-config",
        "--files",
        "--sortr=modified",
        "--null",
        "--path-separator=/",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    if options.hidden {
        args.push("--hidden".into());
    }
    if options.no_ignore {
        args.push("--no-ignore".into());
    }
    if options.follow {
        args.push("--follow".into());
    }
    if let Some(pattern) = pattern {
        args.push(format!("--glob={}", scoped_glob(&query_prefix, pattern)).into());
    }
    args.extend(
        options
            .heavy_directory_globs
            .iter()
            .map(|glob| OsString::from(format!("--glob=!{glob}"))),
    );
    // Different drives have disjoint rooted deny domains. Otherwise rebase
    // those rules from the trusted cwd, never from the model-selected base.
    if let Ok(prefix) = trusted.strip_prefix(&process_cwd) {
        let prefix = literal_prefix(prefix)?;
        let flag = if cfg!(windows) {
            "--iglob=!"
        } else {
            "--glob=!"
        };
        args.extend(
            options
                .deny_globs
                .iter()
                .map(|glob| OsString::from(format!("{flag}{}", scoped_glob(&prefix, glob)))),
        );
    }
    args.extend([
        OsString::from("--"),
        if cwd == process_cwd {
            OsString::from(".")
        } else {
            cwd.clone().into_os_string()
        },
    ]);
    let outcome = search::run(SearchProcess {
        subprocess,
        program: &options.program,
        env: options.env.clone(),
        cwd: process_cwd,
        args,
        context: execution.prepared().context(),
        generation,
        deadline,
        grace: options.termination_grace,
        output_limit: options.max_output_bytes.get(),
    })
    .await?;
    if outcome.signal.is_some() || !matches!(outcome.exit_code, Some(0 | 1)) {
        return Err(ToolRuntimeError::Execution {
            detail: format!(
                "Glob engine exited with {:?}, signal {:?}: {}",
                outcome.exit_code,
                outcome.signal,
                String::from_utf8_lossy(&outcome.stderr.bytes)
            ),
        });
    }
    Ok(outcome.stdout)
}
fn decode(stream: &CapturedStream, root: &Path) -> Result<Vec<String>, ToolRuntimeError> {
    let bytes = &stream.bytes;
    if !bytes.is_empty() && bytes.last() != Some(&0) {
        return Err(ToolRuntimeError::Execution {
            detail: "Glob engine returned an incomplete NUL record".into(),
        });
    }
    let bytes = if stream.truncated {
        let boundary = bytes.iter().position(|byte| *byte == 0).ok_or_else(|| {
            ToolRuntimeError::Execution {
                detail: "Glob output capture cannot retain complete paths".into(),
            }
        })?;
        &bytes[boundary + 1..]
    } else {
        bytes.as_slice()
    };
    bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .rev()
        .map(|path| {
            let path = std::str::from_utf8(path).map_err(|_| ToolRuntimeError::Execution {
                detail: "Glob engine path is not UTF-8".into(),
            })?;
            let path = if Path::new(path).is_absolute() {
                Path::new(path)
                    .strip_prefix(root)
                    .map_err(|_| ToolRuntimeError::Execution {
                        detail: "Glob engine returned a path outside the query root".into(),
                    })?
                    .to_str()
                    .ok_or_else(|| invalid("engine result is not UTF-8"))?
            } else {
                path.strip_prefix("./").unwrap_or(path)
            };
            // rg admits explicit file operands without applying glob filters.
            // A file root is therefore an input error, not a matching empty
            // relative filename. Directory enumeration only emits descendants.
            if path.is_empty() || path == "." {
                return Err(ToolRuntimeError::Execution {
                    detail: "Glob search root must be a directory; engine returned the root itself"
                        .into(),
                });
            }
            #[cfg(windows)]
            {
                Ok(path.replace('\\', "/"))
            }
            #[cfg(not(windows))]
            {
                Ok(path.to_owned())
            }
        })
        .collect::<Result<Vec<_>, ToolRuntimeError>>()
}
