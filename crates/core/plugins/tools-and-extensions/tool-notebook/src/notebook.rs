//! Cell-level notebook editing. The document is parsed fresh for every call:
//! the edit mutates the parsed structure in place, so a shared parse cache
//! would be poisoned for later callers of the same content.
use cordis_plugin_sdk::GenerationCancellation;
use fs_contracts::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tool_execution_contracts::*;

pub const NOTEBOOK_EDIT_TOOL_NAME: &str = "NotebookEdit";
pub const NOTEBOOK_EDIT_SEARCH_HINT: &str = "edit jupyter notebook cell";
pub const NOTEBOOK_EDIT_DESCRIPTION: &str = "Replace, insert or delete one cell of a Jupyter notebook (.ipynb). notebook_path is required. cell_id addresses a cell by its nbformat cell id, falling back to a cell-N index; omit it to insert at the start. mode is replace, insert or delete and defaults to replace. new_source carries the replacement or new cell text; cell_type is code or markdown. replace resets the execution count and outputs of a code cell; replace one past the last cell becomes insert. The file is re-read and version-checked at publication, so a concurrent change is rejected rather than merged.";

/// Trusted bounds for the notebook write path.
#[derive(Clone, Debug)]
pub struct NotebookEditOptions {
    pub main_cwd: std::path::PathBuf,
    pub home: Option<std::path::PathBuf>,
    /// Only paths inside these roots may be read or rewritten. Deny roots win.
    pub allowed: Vec<std::path::PathBuf>,
    pub denied: Vec<std::path::PathBuf>,
    pub cancellation_poll: Duration,
}
impl NotebookEditOptions {
    pub fn new(main_cwd: std::path::PathBuf) -> Self {
        Self {
            main_cwd,
            home: None,
            allowed: Vec::new(),
            denied: Vec::new(),
            cancellation_poll: Duration::from_millis(2),
        }
    }
    pub fn validate(&self) -> Result<(), ToolRuntimeError> {
        if !self.main_cwd.is_absolute()
            || self.home.as_ref().is_some_and(|p| !p.is_absolute())
            || self.allowed.iter().any(|p| !p.is_absolute())
            || self.denied.iter().any(|p| !p.is_absolute())
            || self.cancellation_poll.is_zero()
            || self.cancellation_poll > Duration::from_secs(1)
        {
            return Err(invalid(
                "NotebookEdit requires absolute trusted paths and a finite positive poll",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NotebookEditMode {
    Replace,
    Insert,
    Delete,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NotebookCellType {
    Code,
    Markdown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    notebook_path: String,
    #[serde(default)]
    cell_id: Option<String>,
    #[serde(default)]
    new_source: Option<String>,
    #[serde(default)]
    cell_type: Option<NotebookCellType>,
    #[serde(default)]
    mode: Option<NotebookEditMode>,
}

/// One notebook cell as the tool reads and writes it. Unknown cell fields are
/// preserved instead of discarded.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NotebookCell {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_count: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(NOTEBOOK_EDIT_TOOL_NAME).expect("constant tool name"),
        detail: detail.into(),
    }
}

fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid("expected notebook_path, optional cell_id, new_source, cell_type and mode only")
    })?;
    if input.notebook_path.is_empty() || input.notebook_path.contains('\0') {
        return Err(invalid("notebook_path must be nonempty and NUL-free"));
    }
    if input
        .cell_id
        .as_ref()
        .is_some_and(|cell_id| cell_id.is_empty() || cell_id.contains('\0'))
    {
        return Err(invalid(
            "cell_id must be nonempty and NUL-free when present",
        ));
    }
    if input
        .new_source
        .as_ref()
        .is_some_and(|source| source.contains('\0'))
    {
        return Err(invalid("new_source must be NUL-free"));
    }
    match input.mode.unwrap_or(NotebookEditMode::Replace) {
        NotebookEditMode::Replace | NotebookEditMode::Delete => {}
        NotebookEditMode::Insert if input.cell_type.is_none() => {
            return Err(invalid("cell_type is required when mode is insert"));
        }
        NotebookEditMode::Insert => {}
    }
    if input.mode.unwrap_or(NotebookEditMode::Replace) != NotebookEditMode::Delete
        && input.new_source.is_none()
    {
        return Err(invalid("new_source is required unless mode is delete"));
    }
    Ok(input)
}

/// Freeze the normalized path and LF-normalized source before any policy,
/// approval, guard or body, so every phase assesses the same effective value.
pub(crate) fn rewrite(
    value: Value,
    options: &NotebookEditOptions,
) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value)?;
    let path = expand(&input.notebook_path, options)
        .map_err(|_| invalid("path cannot be normalized as an absolute local path"))?;
    let path = path
        .to_str()
        .ok_or_else(|| invalid("normalized path is not UTF-8"))?
        .to_owned();
    let mut effective = json!({ "notebook_path": path });
    if let Some(cell_id) = input.cell_id {
        effective["cell_id"] = json!(cell_id);
    }
    if let Some(source) = input.new_source {
        effective["new_source"] = json!(source.replace("\r\n", "\n").replace('\r', "\n"));
    }
    if let Some(cell_type) = input.cell_type {
        effective["cell_type"] = json!(cell_type);
    }
    effective["mode"] = json!(input.mode.unwrap_or(NotebookEditMode::Replace));
    Ok(effective)
}

pub(crate) fn validate_effective(value: &Value) -> Result<(), ToolRuntimeError> {
    let input = parse(value)?;
    let path = expand(
        &input.notebook_path,
        &NotebookEditOptions {
            main_cwd: std::path::PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }),
            home: None,
            allowed: Vec::new(),
            denied: Vec::new(),
            cancellation_poll: Duration::from_millis(2),
        },
    )
    .map_err(|_| invalid("effective notebook_path must be normalized and absolute"))?;
    if path.to_str() != Some(input.notebook_path.as_str())
        || input
            .new_source
            .as_ref()
            .is_some_and(|source| source.contains('\r'))
        || value.get("mode").is_none()
    {
        return Err(invalid(
            "effective NotebookEdit input must retain its normalized path, LF text and mode",
        ));
    }
    Ok(())
}

/// Expand only trusted cwd/home data; no filesystem observation occurs here.
fn expand(
    input: &str,
    options: &NotebookEditOptions,
) -> Result<std::path::PathBuf, ToolRuntimeError> {
    let path = if input == "~" || input.starts_with("~/") || input.starts_with("~\\") {
        options
            .home
            .as_deref()
            .ok_or_else(|| invalid("home expansion requires a trusted home directory"))?
            .join(input.get(2..).unwrap_or(""))
    } else {
        let path = Path::new(input);
        #[cfg(windows)]
        if path.has_root() && !path.is_absolute()
            || (!path.is_absolute()
                && matches!(
                    path.components().next(),
                    Some(std::path::Component::Prefix(_))
                ))
        {
            return Err(invalid(
                "drive-relative and rooted-relative paths are unavailable",
            ));
        }
        if path.is_absolute() {
            path.to_owned()
        } else {
            options.main_cwd.join(path)
        }
    };
    normalize(&path)
}

fn normalize(path: &Path) -> Result<std::path::PathBuf, ToolRuntimeError> {
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(invalid(
            "file paths must resolve to absolute NUL-free paths",
        ));
    }
    let mut normalized = std::path::PathBuf::new();
    for component in path.components() {
        #[cfg(windows)]
        if let std::path::Component::Normal(name) = component {
            let name = name
                .to_str()
                .ok_or_else(|| invalid("file paths must be UTF-8"))?;
            let base = name
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end_matches(' ')
                .to_ascii_uppercase();
            let device = matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) || base
                .strip_prefix("COM")
                .or_else(|| base.strip_prefix("LPT"))
                .is_some_and(|suffix| {
                    matches!(
                        suffix,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                });
            if name.contains(':') || name.ends_with(['.', ' ']) || device {
                return Err(invalid(
                    "streams, device names and trailing dot/space aliases are unavailable",
                ));
            }
        }
        match component {
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

/// Whether the target lies inside an allowed root and outside every deny root.
pub(crate) fn grants(options: &NotebookEditOptions, target: &Path) -> bool {
    let within = |root: &Path| {
        target
            .components()
            .zip(root.components())
            .all(|(got, wanted)| {
                got.as_os_str()
                    .to_str()
                    .zip(wanted.as_os_str().to_str())
                    .is_some_and(|(a, b)| {
                        if cfg!(windows) {
                            a.eq_ignore_ascii_case(b)
                        } else {
                            a == b
                        }
                    })
            })
            && target.components().count() >= root.components().count()
    };
    !options.denied.iter().any(|root| within(root))
        && options.allowed.iter().any(|root| within(root))
}

/// Resolve the addressed cell: real nbformat cell id first, `cell-N` index second.
/// A numeric index equal to the cell count is returned so `replace` can turn
/// into an append; every other miss stays a miss.
pub fn resolve_cell(cells: &[Value], cell_id: &str) -> Option<usize> {
    cells
        .iter()
        .position(|cell| cell.get("id").and_then(Value::as_str) == Some(cell_id))
        .or_else(|| {
            cell_id
                .strip_prefix("cell-")
                .and_then(|index| index.parse::<usize>().ok())
                .filter(|index| *index <= cells.len())
        })
}

/// Parse the notebook without any memoization, so the in-place edit below can
/// never poison a shared parse of the same content.
pub fn parse_document(text: &str) -> Result<Value, ToolRuntimeError> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| invalid("Notebook is not valid JSON"))?;
    if !value.get("cells").is_some_and(Value::is_array) {
        return Err(invalid("Notebook is not valid JSON"));
    }
    Ok(value)
}

fn cell_array(document: &mut Value) -> Result<&mut Vec<Value>, ToolRuntimeError> {
    document
        .get_mut("cells")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("Notebook is not valid JSON"))
}

/// Apply one cell edit in place. Returns the resolved cell index and the id of
/// the cell the edit addressed or created.
pub fn apply_edit(
    document: &mut Value,
    cell_id: Option<&str>,
    mode: NotebookEditMode,
    new_source: Option<&str>,
    cell_type: Option<NotebookCellType>,
) -> Result<(usize, Option<String>), ToolRuntimeError> {
    let cells = cell_array(document)?;
    let index = match cell_id {
        Some(cell_id) => {
            let resolved = resolve_cell(cells, cell_id)
                .ok_or_else(|| invalid("Cell with the given id or cell-N index was not found"))?;
            match mode {
                // insert lands after the addressed cell; an index equal to the
                // cell count appends instead.
                NotebookEditMode::Insert if resolved < cells.len() => resolved + 1,
                _ => resolved,
            }
        }
        None => 0,
    };
    // replace one past the last cell is an insert, matching the design's
    // out-of-range fallback.
    let mode = if mode == NotebookEditMode::Replace && index >= cells.len() {
        NotebookEditMode::Insert
    } else {
        mode
    };
    match mode {
        NotebookEditMode::Delete => {
            cells
                .get(index)
                .ok_or_else(|| invalid("Cell with the given id or cell-N index was not found"))?;
            cells.remove(index);
            Ok((index, None))
        }
        NotebookEditMode::Insert => {
            let cell_type =
                cell_type.ok_or_else(|| invalid("cell_type is required when mode is insert"))?;
            let cell = new_cell(new_source.unwrap_or_default(), cell_type);
            let id = cell.get("id").and_then(Value::as_str).map(str::to_owned);
            cells.insert(index, cell);
            Ok((index, id))
        }
        NotebookEditMode::Replace => {
            let cell = cells
                .get_mut(index)
                .ok_or_else(|| invalid("Cell with the given id or cell-N index was not found"))?;
            cell["source"] = source_value(new_source.unwrap_or_default());
            if cell.get("cell_type").and_then(Value::as_str) == Some("code") {
                cell["execution_count"] = Value::Null;
                cell["outputs"] = json!([]);
            }
            if let Some(cell_type) = cell_type {
                cell["cell_type"] = json!(cell_type);
            }
            Ok((
                index,
                cell.get("id").and_then(Value::as_str).map(str::to_owned),
            ))
        }
    }
}

fn source_value(source: &str) -> Value {
    // nbformat stores source either as one string or as a list of lines with
    // their terminators. A single string is valid and avoids splitting issues.
    Value::String(source.to_owned())
}

fn new_cell(source: &str, cell_type: NotebookCellType) -> Value {
    let mut cell = Map::new();
    cell.insert("cell_type".into(), json!(cell_type));
    cell.insert("execution_count".into(), Value::Null);
    cell.insert("metadata".into(), json!({}));
    cell.insert("outputs".into(), json!([]));
    cell.insert("source".into(), source_value(source));
    if cell_type == NotebookCellType::Markdown {
        cell.remove("execution_count");
        cell.remove("outputs");
    }
    Value::Object(cell)
}

/// Serialize the edited notebook with the canonical one-space indent used by
/// Jupyter, appending the trailing newline nbformat files carry.
pub fn render(document: &Value) -> Result<String, ToolRuntimeError> {
    let mut text =
        serde_json::to_string_pretty(document).map_err(|_| ToolRuntimeError::Execution {
            detail: "Notebook serialization failed".into(),
        })?;
    // serde_json's pretty printer uses two spaces; nbformat uses one.
    text = reindent(&text);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

/// Convert two-space JSON indentation to nbformat's one-space indentation.
fn reindent(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start_matches(' ');
        let indent = (line.len() - trimmed.len()) / 2;
        out.extend(std::iter::repeat_n(' ', indent));
        out.push_str(trimmed);
    }
    out
}

/// Preserve the original encoding and line endings of the notebook text.
pub fn preserve_line_endings(original: &str, rendered: &str) -> String {
    if original.contains("\r\n") {
        rendered.replace('\n', "\r\n")
    } else {
        rendered.to_owned()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    notebook_path: String,
    cell_id: Option<String>,
    cell_type: Option<NotebookCellType>,
    edit_mode: NotebookEditMode,
    /// Bounded prefix of the edited cell's source, for the diff card.
    source: String,
    source_truncated: bool,
    committed: bool,
    error: Option<String>,
}

fn raw(output: Output) -> Result<ToolBodyOutput, ToolRuntimeError> {
    serde_json::to_value(output)
        .map(|value| ToolBodyOutput::Produced(ToolRawOutput::new(value)))
        .map_err(|_| ToolRuntimeError::Execution {
            detail: "NotebookEdit output serialization failed".into(),
        })
}

fn known(
    notebook_path: &str,
    cell_id: Option<&str>,
    cell_type: Option<NotebookCellType>,
    edit_mode: NotebookEditMode,
    message: impl Into<String>,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    raw(Output {
        notebook_path: notebook_path.to_owned(),
        cell_id: cell_id.map(str::to_owned),
        cell_type,
        edit_mode,
        source: String::new(),
        source_truncated: false,
        committed: false,
        error: Some(message.into()),
    })
}

fn denied(_path: &str) -> ToolBodyOutput {
    ToolBodyOutput::Denied {
        reason: "NotebookEdit target is denied by file preflight".into(),
        code: Some("file_access_denied".into()),
    }
}

/// Build the NotebookEdit definition over the canonical filesystem service.
pub fn definition(
    options: Arc<NotebookEditOptions>,
    fs: Arc<FileSystemService>,
    owner: GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
    policy: ToolPolicyId,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let guard_options = options.clone();
    Ok(ToolDefinition::new(
        ToolName::new(NOTEBOOK_EDIT_TOOL_NAME)?,
        NOTEBOOK_EDIT_DESCRIPTION,
        json!({"type":"object","additionalProperties":false,"required":["notebook_path"],"properties":{
            "notebook_path":{"type":"string","minLength":1},
            "cell_id":{"type":"string","minLength":1},
            "new_source":{"type":"string"},
            "cell_type":{"type":"string","enum":["code","markdown"]},
            "mode":{"type":"string","enum":["replace","insert","delete"]}}}),
        capabilities,
        None,
        Arc::new(move |execution| {
            let (options, fs, owner) = (options.clone(), fs.clone(), owner.clone());
            Box::pin(async move { execute(&options, &fs, owner, execution).await })
        }),
        Arc::new(describe),
    )?
    .with_effect(ToolEffect::Mutating)
    .with_subject_path(Arc::new(|value| {
        value
            .get("notebook_path")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }))
    .with_required_rewrites(vec![rewrite])
    .with_required_before(vec![policy])
    .with_validate_input(Arc::new(|value| validate_effective(value)))
    .with_guard(Arc::new(move |input| {
        let options = guard_options.clone();
        Box::pin(async move {
            Ok(match preflight(&options, input).await? {
                PreToolDecision::Deny { reason } => ToolGuardDecision::Deny { reason },
                PreToolDecision::Allow | PreToolDecision::Ask { .. } => ToolGuardDecision::Allow,
            })
        })
    })))
}

/// Before-policy check for the bound registration. KIA preflight is a recorded
/// design gap for NotebookEdit, so this only enforces the explicit path grants.
pub(crate) async fn preflight(
    options: &NotebookEditOptions,
    input: Arc<ToolPolicyInput>,
) -> Result<PreToolDecision, ToolRuntimeError> {
    let args = parse(input.effective_arguments())?;
    let path = Path::new(&args.notebook_path);
    if !grants(options, path) {
        return Ok(PreToolDecision::Deny {
            reason: "NotebookEdit path is outside explicit write grants or is denied".into(),
        });
    }
    Ok(PreToolDecision::Allow)
}

/// Execute the edit. The whole read-check-write sequence runs inside one
/// generation; the version check is the optimistic concurrency control.
async fn execute(
    options: &NotebookEditOptions,
    fs: &FileSystemService,
    owner: GenerationCancellation,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    let path = Path::new(&input.notebook_path);
    if !grants(options, path) {
        return Ok(denied(&input.notebook_path));
    }
    let request = execution.prepared().context().request();
    let origin = ToolCallOrigin::from_context(request);
    let control = NotebookControl::new(
        origin,
        ToolCancellationView::new(request.cancellation_token.clone()),
        owner,
        options.cancellation_poll,
    );
    let target = match control
        .run(fs.resolve(path, None, control.signal()))
        .await?
    {
        Ok(target) => target,
        Err(error) => return fs_error(error, &input),
    };
    let physical = fs.process_path(&target);
    if !grants(options, &physical) {
        return Ok(denied(&input.notebook_path));
    }
    let extension = physical
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    if !extension.eq_ignore_ascii_case("ipynb") {
        return known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "File must be a Jupyter notebook (.ipynb file). For editing other file types, use the Edit tool.",
        );
    }
    let read = match control.run(fs.read_text(&target, control.signal())).await? {
        Ok(read) => read,
        Err(error) => return fs_error(error, &input),
    };
    let mut document = match parse_document(&read.text) {
        Ok(document) => document,
        Err(_) => {
            return known(
                &input.notebook_path,
                input.cell_id.as_deref(),
                input.cell_type,
                input.mode.unwrap_or(NotebookEditMode::Replace),
                "Notebook is not valid JSON",
            );
        }
    };
    let mode = input.mode.unwrap_or(NotebookEditMode::Replace);
    let (_index, cell_id) = match apply_edit(
        &mut document,
        input.cell_id.as_deref(),
        mode,
        input.new_source.as_deref(),
        input.cell_type,
    ) {
        Ok(edit) => edit,
        Err(error) => {
            return known(
                &input.notebook_path,
                input.cell_id.as_deref(),
                input.cell_type,
                mode,
                error
                    .to_string()
                    .trim_start_matches("tool input is invalid: ")
                    .to_owned(),
            );
        }
    };
    let rendered = render(&document)?;
    let updated = preserve_line_endings(&read.text, &rendered);
    let outcome = match control
        .settle_write(fs.write_text(
            &target,
            &updated,
            FsWriteIntent::ReplaceIfVersion {
                version: read.version.clone(),
            },
            control.signal(),
        ))
        .await?
    {
        Ok(outcome) => outcome,
        Err(error) => return fs_error(error, &input),
    };
    if outcome.operation != FsWriteOperation::Update {
        return Err(ToolRuntimeError::Execution {
            detail: "filesystem returned an unexpected notebook mutation receipt".into(),
        });
    }
    let source = input.new_source.clone().unwrap_or_default();
    let cut = source.len().min(options.max_source_bytes());
    let source = source.get(..cut).unwrap_or_default().to_owned();
    let source_truncated = cut < input.new_source.as_deref().unwrap_or_default().len();
    raw(Output {
        notebook_path: input.notebook_path,
        cell_id,
        cell_type: input.cell_type,
        edit_mode: mode,
        source,
        source_truncated,
        committed: true,
        error: None,
    })
}

impl NotebookEditOptions {
    /// Longest source prefix echoed in the diff card.
    pub fn max_source_bytes(&self) -> usize {
        64 * 1024
    }
}

fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "NotebookEdit descriptor received invalid raw output".into(),
        })?;
    let content = match &output.error {
        Some(error) => error.clone(),
        None => {
            let subject = output
                .cell_id
                .as_deref()
                .map(|id| format!("cell {id}"))
                .unwrap_or_else(|| "cell 0".to_owned());
            match output.edit_mode {
                NotebookEditMode::Replace => {
                    format!("Replaced {subject} in {}", output.notebook_path)
                }
                NotebookEditMode::Insert => {
                    format!("Inserted {subject} in {}", output.notebook_path)
                }
                NotebookEditMode::Delete => {
                    format!("Deleted {subject} in {}", output.notebook_path)
                }
            }
        }
    };
    Ok(ToolResult {
        content,
        structured: Some(serde_json::to_value(&output).map_err(|_| {
            ToolRuntimeError::Execution {
                detail: "NotebookEdit descriptor serialization failed".into(),
            }
        })?),
        truncated: output.source_truncated,
        is_error: output.error.is_some(),
    })
}

fn fs_error(error: FsError, input: &Input) -> Result<ToolBodyOutput, ToolRuntimeError> {
    match error.code {
        FsErrorCode::Aborted => Err(ToolRuntimeError::Cancelled),
        FsErrorCode::Unavailable => Err(ToolRuntimeError::Unavailable),
        FsErrorCode::IoError => Err(ToolRuntimeError::Execution {
            detail: "NotebookEdit filesystem operation did not complete with a known result".into(),
        }),
        FsErrorCode::NotFound => known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "Notebook file does not exist",
        ),
        FsErrorCode::NotRegularFile | FsErrorCode::NotDirectory => known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "NotebookEdit requires a regular-file notebook",
        ),
        FsErrorCode::NotText => known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "NotebookEdit requires supported UTF-8 text",
        ),
        FsErrorCode::TooLarge => known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "Notebook is too large to process",
        ),
        FsErrorCode::StaleVersion => known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "Notebook changed while it was being edited; read it again before retrying",
        ),
        FsErrorCode::PermissionDenied => known(
            &input.notebook_path,
            input.cell_id.as_deref(),
            input.cell_type,
            input.mode.unwrap_or(NotebookEditMode::Replace),
            "Host permissions denied the notebook edit",
        ),
        FsErrorCode::AlreadyExists
        | FsErrorCode::EditNotFound
        | FsErrorCode::AmbiguousEdit
        | FsErrorCode::PatchMismatch
        | FsErrorCode::SameTarget => Err(ToolRuntimeError::Execution {
            detail: "Filesystem returned an unexpected error for a notebook edit".into(),
        }),
    }
}

/// Cancellation, deadline and owner-stop control for one notebook call.
struct NotebookControl {
    origin: ToolCallOrigin,
    caller: ToolCancellationView,
    owner: GenerationCancellation,
    private: core_contracts::CancellationToken,
    poll: Duration,
}
impl Drop for NotebookControl {
    fn drop(&mut self) {
        self.private.cancel();
    }
}
impl NotebookControl {
    fn new(
        origin: ToolCallOrigin,
        caller: ToolCancellationView,
        owner: GenerationCancellation,
        poll: Duration,
    ) -> Self {
        Self {
            origin,
            caller,
            owner,
            private: core_contracts::CancellationToken::new(),
            poll,
        }
    }
    fn signal(&self) -> &core_contracts::CancellationToken {
        &self.private
    }
    fn stopped(&self) -> Option<ToolRuntimeError> {
        if self.owner.is_cancelled() {
            Some(ToolRuntimeError::Unavailable)
        } else if self.caller.is_cancelled() {
            Some(ToolRuntimeError::Cancelled)
        } else if std::time::Instant::now() >= self.origin.deadline() {
            Some(ToolRuntimeError::Timeout)
        } else {
            None
        }
    }
    async fn run<F: std::future::Future>(&self, future: F) -> Result<F::Output, ToolRuntimeError> {
        if let Some(error) = self.stopped() {
            self.private.cancel();
            return Err(error);
        }
        tokio::pin!(future);
        loop {
            tokio::select! {
                value = &mut future => return self.stopped().map_or(Ok(value), Err),
                () = tokio::time::sleep(self.poll) => {
                    if let Some(error) = self.stopped() {
                        self.private.cancel();
                        let _ = future.await;
                        return Err(error);
                    }
                }
            }
        }
    }
    async fn settle_write<F: std::future::Future>(
        &self,
        future: F,
    ) -> Result<F::Output, ToolRuntimeError> {
        if let Some(error) = self.stopped() {
            self.private.cancel();
            return Err(error);
        }
        tokio::pin!(future);
        loop {
            tokio::select! {
                value = &mut future => return Ok(value),
                () = tokio::time::sleep(self.poll) => {
                    if self.stopped().is_some() {
                        self.private.cancel();
                        return Ok(future.await);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/notebook.rs"]
mod tests;
