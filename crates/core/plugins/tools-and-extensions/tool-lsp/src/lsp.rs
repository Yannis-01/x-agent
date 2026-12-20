//! The LSP tool: one closed schema over nine operations, dispatch through the
//! injected language service, a file-size gate and gitignore filtering of
//! location results.
use language_service_contracts::{
    CallEdge, CallHierarchyItem, Hover, LanguageService, LanguageServiceHandle, LspPosition,
    LspResult, Symbol, SymbolLocation,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tool_execution_contracts::*;

pub const LSP_TOOL_NAME: &str = "LSP";
pub const LSP_SEARCH_HINT: &str = "code symbols definition references";
pub const LSP_DESCRIPTION: &str = "Communicate with Language Server Protocol (LSP) servers to acquire code intelligence.\n\n\
    Supported operations:\n\
    - goToDefinition: where a symbol is defined\n\
    - findReferences: all references to a symbol\n\
    - hover: documentation and type information for a symbol\n\
    - documentSymbol: all symbols (functions, classes, variables) in a document\n\
    - workspaceSymbol: symbols across the whole workspace\n\
    - goToImplementation: implementations of an interface or abstract method\n\
    - prepareCallHierarchy: a call hierarchy item at a position\n\
    - incomingCalls: all callers of the function at a position\n\
    - outgoingCalls: the functions and methods called by the function at a position\n\n\
    Position-based operations take filePath, line and character. Line and character are 1-based, as editors show them; workspaceSymbol takes query instead of a position.\n\n\
    Note: an LSP server must be configured for the file type. When no server is available, the result carries guidance text rather than a failure.";
/// Files above this size are refused: analysing them would occupy the language
/// server for a long time and produce very large results.
pub const LSP_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Paths per gitignore check batch.
pub const LSP_GITIGNORE_BATCH: usize = 50;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LspOperation {
    GoToDefinition,
    FindReferences,
    Hover,
    DocumentSymbol,
    WorkspaceSymbol,
    GoToImplementation,
    PrepareCallHierarchy,
    IncomingCalls,
    OutgoingCalls,
}
impl LspOperation {
    pub const ALL: [LspOperation; 9] = [
        LspOperation::GoToDefinition,
        LspOperation::FindReferences,
        LspOperation::Hover,
        LspOperation::DocumentSymbol,
        LspOperation::WorkspaceSymbol,
        LspOperation::GoToImplementation,
        LspOperation::PrepareCallHierarchy,
        LspOperation::IncomingCalls,
        LspOperation::OutgoingCalls,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            LspOperation::GoToDefinition => "goToDefinition",
            LspOperation::FindReferences => "findReferences",
            LspOperation::Hover => "hover",
            LspOperation::DocumentSymbol => "documentSymbol",
            LspOperation::WorkspaceSymbol => "workspaceSymbol",
            LspOperation::GoToImplementation => "goToImplementation",
            LspOperation::PrepareCallHierarchy => "prepareCallHierarchy",
            LspOperation::IncomingCalls => "incomingCalls",
            LspOperation::OutgoingCalls => "outgoingCalls",
        }
    }
}

/// One symbol or location as reported to the model.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct LspSymbol {
    pub name: String,
    pub kind: Option<String>,
    pub path: Option<String>,
    pub line: Option<u32>,
    pub character: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<LspSymbol>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Input {
    operation: LspOperation,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    character: Option<u32>,
    #[serde(default)]
    query: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    operation: LspOperation,
    result: String,
    symbols: Vec<LspSymbol>,
    result_count: usize,
    file_count: usize,
    error: Option<String>,
}

fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new(LSP_TOOL_NAME).expect("constant tool name"),
        detail: detail.into(),
    }
}

fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid("expected operation plus filePath, line, character and optional query only")
    })?;
    if let Some(path) = input.file_path.as_ref() {
        if path.is_empty() || path.contains('\0') {
            return Err(invalid(
                "filePath must be nonempty and NUL-free when present",
            ));
        }
    }
    if input
        .query
        .as_ref()
        .is_some_and(|query| query.contains('\0'))
    {
        return Err(invalid("query must be NUL-free"));
    }
    let positional = matches!(
        input.operation,
        LspOperation::GoToDefinition
            | LspOperation::FindReferences
            | LspOperation::Hover
            | LspOperation::DocumentSymbol
            | LspOperation::GoToImplementation
            | LspOperation::PrepareCallHierarchy
            | LspOperation::IncomingCalls
            | LspOperation::OutgoingCalls
    );
    if positional {
        if input.file_path.is_none() {
            return Err(invalid("filePath is required for this operation"));
        }
        if matches!(input.operation, LspOperation::DocumentSymbol) {
            // documentSymbol addresses a file, not a position.
        } else if input.line.is_none() || input.character.is_none() {
            return Err(invalid(
                "line and character are required for this operation",
            ));
        }
        if let (Some(line), Some(character)) = (input.line, input.character) {
            if line == 0 || character == 0 {
                return Err(invalid("line and character are 1-based"));
            }
        }
    }
    if input.operation == LspOperation::WorkspaceSymbol && input.file_path.is_some() {
        return Err(invalid(
            "workspaceSymbol does not take filePath; use query instead",
        ));
    }
    Ok(input)
}

/// Freeze the normalized path and the effective query before any policy or
/// body runs.
pub(crate) fn rewrite(value: Value, options: &LspOptions) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value)?;
    let mut effective = json!({ "operation": input.operation });
    if let Some(path) = input.file_path.as_ref() {
        let path = expand(path, options)?;
        effective["filePath"] = json!(path);
    }
    if let Some(line) = input.line {
        effective["line"] = json!(line);
    }
    if let Some(character) = input.character {
        effective["character"] = json!(character);
    }
    if let Some(query) = input.query {
        effective["query"] = json!(query);
    }
    Ok(effective)
}

pub(crate) fn validate_effective(value: &Value) -> Result<(), ToolRuntimeError> {
    parse(value)?;
    if let Some(path) = value.get("filePath").and_then(Value::as_str)
        && !Path::new(path).is_absolute()
    {
        return Err(invalid("effective filePath must be absolute"));
    }
    Ok(())
}

fn expand(input: &str, options: &LspOptions) -> Result<String, ToolRuntimeError> {
    let path = Path::new(input);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        options.main_cwd.join(path)
    };
    if !absolute.is_absolute() {
        return Err(invalid("filePath cannot be resolved to an absolute path"));
    }
    absolute
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid("filePath must be UTF-8"))
}

/// Trusted bounds for the LSP tool.
#[derive(Clone, Debug)]
pub struct LspOptions {
    pub main_cwd: PathBuf,
    pub cancellation_poll: Duration,
}
impl LspOptions {
    pub fn new(main_cwd: PathBuf) -> Self {
        Self {
            main_cwd,
            cancellation_poll: Duration::from_millis(2),
        }
    }
    pub fn validate(&self) -> Result<(), ToolRuntimeError> {
        if !self.main_cwd.is_absolute()
            || self.cancellation_poll.is_zero()
            || self.cancellation_poll > Duration::from_secs(1)
        {
            return Err(invalid(
                "LSP requires an absolute trusted directory and a finite positive poll",
            ));
        }
        Ok(())
    }
}

/// Decide whether a path is ignored by the workspace's ignore rules.
pub trait Gitignore: Send + Sync + 'static {
    /// Returns the ignored subset of `paths`. Implementations batch the check;
    /// a batch that runs out of budget answers for the paths it resolved.
    fn is_ignored(&self, paths: &[PathBuf]) -> Vec<bool>;
}

pub type SharedGitignore = Arc<dyn Gitignore>;

/// Assemble the LSP definition over a handle that resolves the current language service per call.
pub fn definition(
    language: LanguageServiceHandle,
    ignore: SharedGitignore,
    directory: PathBuf,
    owner: cordis_plugin_sdk::GenerationCancellation,
    capabilities: Vec<ToolCapability>,
    rewrite: ToolInputRewriteRegistration,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let operations = LspOperation::ALL
        .iter()
        .map(|operation| operation.as_str())
        .collect::<Vec<_>>();
    Ok(ToolDefinition::new(
        ToolName::new(LSP_TOOL_NAME)?,
        LSP_DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["operation"],
            "properties": {
                "operation": {"type": "string", "enum": operations},
                "filePath": {"type": "string", "minLength": 1},
                "line": {"type": "integer"},
                "character": {"type": "integer"},
                "query": {"type": "string"}
            }
        }),
        capabilities,
        Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let (language, ignore, owner, directory) = (
                language.clone(),
                ignore.clone(),
                owner.clone(),
                directory.clone(),
            );
            Box::pin(async move {
                // 每次调用都重新解析：宿主重新挂载后会发布新的服务，装配时保存的
                // 服务对象会一直指向已退役的那一版。
                let Some(language) = language.get() else {
                    return unconnected(execution);
                };
                execute(&*language, &*ignore, &directory, owner, execution).await
            })
        }),
        Arc::new(describe),
    )?
    .with_effect(ToolEffect::ReadOnly)
    .with_subject_path(Arc::new(|value| {
        value
            .get("filePath")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }))
    .with_required_rewrites(vec![rewrite])
    .with_validate_input(Arc::new(|value| validate_effective(value))))
}

/// 没有可用语言服务时的结果：属于降级而不是错误，模型据此换用其他方式。
fn unconnected(execution: ToolExecution) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let operation = parse(execution.prepared().effective_arguments())?.operation;
    raw(Output {
        operation,
        result: "No language server is connected; LSP operations are unavailable in this session."
            .into(),
        symbols: Vec::new(),
        result_count: 0,
        file_count: 0,
        error: None,
    })
}
async fn execute(
    language: &dyn LanguageService,
    ignore: &dyn Gitignore,
    directory: &Path,
    owner: cordis_plugin_sdk::GenerationCancellation,
    execution: ToolExecution,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let input = parse(execution.prepared().effective_arguments())?;
    if owner.is_cancelled() {
        return Err(ToolRuntimeError::Unavailable);
    }
    let path = input.file_path.as_deref().map(Path::new);
    let connected = match path {
        Some(path) => language.is_connected(path).await,
        // 工作区符号查询不针对某个文件，按会话的工作目录判断。
        None => language.is_connected(directory).await,
    };
    if !connected {
        return unconnected(execution);
    }
    if let Some(path) = path
        && let Some(size) = file_size(path)
        && size > LSP_MAX_FILE_BYTES
    {
        return raw(Output {
            operation: input.operation,
            result: format!(
                "File is too large for LSP analysis ({} MB exceeds the 10 MB limit).",
                size / 1_000_000
            ),
            symbols: Vec::new(),
            result_count: 0,
            file_count: 0,
            error: None,
        });
    }
    if input.operation == LspOperation::WorkspaceSymbol {
        let found = language
            .workspace_symbols(directory, input.query.as_deref().unwrap_or(""))
            .await;
        return match settle(found) {
            Settled::Missing => raw(Output {
                operation: input.operation,
                result: "No LSP server available for workspace symbols".into(),
                symbols: Vec::new(),
                result_count: 0,
                file_count: 0,
                error: None,
            }),
            Settled::Failed(error) => raw(failed(input.operation, error)),
            Settled::Found(found) => match symbols(input.operation, Some(found), ignore) {
                Some(output) => raw(output),
                None => raw(Output {
                    operation: input.operation,
                    result: "No LSP server available for workspace symbols".into(),
                    symbols: Vec::new(),
                    result_count: 0,
                    file_count: 0,
                    error: None,
                }),
            },
        };
    }
    let path = path.ok_or_else(|| invalid("filePath is required for this operation"))?;
    let position = LspPosition {
        line: input.line.unwrap_or(1).saturating_sub(1),
        character: input.character.unwrap_or(1).saturating_sub(1),
    };
    let result = match input.operation {
        LspOperation::GoToDefinition => match settle(language.definition(path, position).await) {
            Settled::Missing => None,
            Settled::Failed(error) => Some(failed(input.operation, error)),
            Settled::Found(found) => locations(input.operation, Some(found), ignore),
        },
        LspOperation::FindReferences => match settle(language.references(path, position).await) {
            Settled::Missing => None,
            Settled::Failed(error) => Some(failed(input.operation, error)),
            Settled::Found(found) => locations(input.operation, Some(found), ignore),
        },
        LspOperation::Hover => match settle(language.hover(path, position).await) {
            Settled::Missing => None,
            Settled::Failed(error) => Some(failed(input.operation, error)),
            Settled::Found(Hover { contents }) => Some(Output {
                operation: input.operation,
                result: contents.clone(),
                symbols: Vec::new(),
                result_count: 1,
                file_count: if contents.is_empty() { 0 } else { 1 },
                error: None,
            }),
        },
        LspOperation::DocumentSymbol => match settle(language.document_symbols(path).await) {
            Settled::Missing => None,
            Settled::Failed(error) => Some(failed(input.operation, error)),
            Settled::Found(found) => symbols(input.operation, Some(found), ignore),
        },
        LspOperation::WorkspaceSymbol => match settle(
            language
                .workspace_symbols(directory, input.query.as_deref().unwrap_or(""))
                .await,
        ) {
            Settled::Missing => None,
            Settled::Failed(error) => Some(failed(input.operation, error)),
            Settled::Found(found) => symbols(input.operation, Some(found), ignore),
        },
        LspOperation::GoToImplementation => {
            match settle(language.implementation(path, position).await) {
                Settled::Missing => None,
                Settled::Failed(error) => Some(failed(input.operation, error)),
                Settled::Found(found) => locations(input.operation, Some(found), ignore),
            }
        }
        LspOperation::PrepareCallHierarchy => {
            match settle(language.call_hierarchy_prepare(path, position).await) {
                Settled::Missing => None,
                Settled::Failed(error) => Some(failed(input.operation, error)),
                Settled::Found(found) => call_items(input.operation, Some(found)),
            }
        }
        LspOperation::IncomingCalls => {
            match settle(language.call_hierarchy_prepare(path, position).await) {
                Settled::Missing => None,
                Settled::Failed(error) => Some(failed(input.operation, error)),
                Settled::Found(items) if items.is_empty() => Some(Output {
                    operation: input.operation,
                    result: "No call hierarchy item found at this position".into(),
                    symbols: Vec::new(),
                    result_count: 0,
                    file_count: 0,
                    error: None,
                }),
                Settled::Found(items) => match settle(language.incoming_calls(&items[0]).await) {
                    Settled::Missing => None,
                    Settled::Failed(error) => Some(failed(input.operation, error)),
                    Settled::Found(found) => call_edges(input.operation, Some(found)),
                },
            }
        }
        LspOperation::OutgoingCalls => {
            match settle(language.call_hierarchy_prepare(path, position).await) {
                Settled::Missing => None,
                Settled::Failed(error) => Some(failed(input.operation, error)),
                Settled::Found(items) if items.is_empty() => Some(Output {
                    operation: input.operation,
                    result: "No call hierarchy item found at this position".into(),
                    symbols: Vec::new(),
                    result_count: 0,
                    file_count: 0,
                    error: None,
                }),
                Settled::Found(items) => match settle(language.outgoing_calls(&items[0]).await) {
                    Settled::Missing => None,
                    Settled::Failed(error) => Some(failed(input.operation, error)),
                    Settled::Found(found) => call_edges(input.operation, Some(found)),
                },
            }
        }
    };
    match result {
        Some(output) => raw(output),
        None => raw(Output {
            operation: input.operation,
            result: format!(
                "No LSP server available for file type: {}",
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("(none)")
            ),
            symbols: Vec::new(),
            result_count: 0,
            file_count: 0,
            error: None,
        }),
    }
}

/// 一次语言服务请求经过归类后的结果。
enum Settled<T> {
    /// 没有负责这类文件的服务器。
    Missing,
    /// 服务器处理了请求但返回了错误或超时。
    Failed(String),
    Found(T),
}

/// 把宿主的结果归类，让每个调用点用同样的方式区分“没有服务器”和“服务器出错”。
fn settle<T>(found: LspResult<T>) -> Settled<T> {
    match found {
        None => Settled::Missing,
        Some(Err(error)) => Settled::Failed(error),
        Some(Ok(found)) => Settled::Found(found),
    }
}

/// 服务器返回错误时的输出。错误原因写进 `error`，结果文本保持固定。
fn failed(operation: LspOperation, error: String) -> Output {
    Output {
        operation,
        result: "The language server reported an error".into(),
        symbols: Vec::new(),
        result_count: 0,
        file_count: 0,
        error: Some(error),
    }
}

fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|metadata| metadata.len())
}

fn locations(
    operation: LspOperation,
    found: Option<Vec<SymbolLocation>>,
    ignore: &dyn Gitignore,
) -> Option<Output> {
    let found = found?;
    let kept = filter_locations(found, ignore);
    let file_count = kept
        .iter()
        .map(|location| location.path.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let symbols = kept
        .iter()
        .map(|location| LspSymbol {
            name: String::new(),
            kind: None,
            path: location.path.to_str().map(str::to_owned),
            line: location.position.map(|position| position.line + 1),
            character: location.position.map(|position| position.character + 1),
            children: Vec::new(),
        })
        .collect::<Vec<_>>();
    let result_count = symbols.len();
    Some(Output {
        operation,
        result: if result_count == 0 {
            "No results found".into()
        } else {
            format!("{result_count} result(s) across {file_count} file(s)")
        },
        symbols,
        result_count,
        file_count,
        error: None,
    })
}

fn symbols(
    operation: LspOperation,
    found: Option<Vec<Symbol>>,
    ignore: &dyn Gitignore,
) -> Option<Output> {
    let found = found?;
    let symbols = found
        .into_iter()
        .filter(|symbol| visible(symbol, ignore))
        .map(|symbol| project_symbol(symbol, ignore))
        .collect::<Vec<_>>();
    let result_count = count_symbols(&symbols);
    let file_count = symbols
        .iter()
        .filter_map(|symbol| symbol.path.as_ref())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    Some(Output {
        operation,
        result: if result_count == 0 {
            "No results found".into()
        } else {
            format!("{result_count} symbol(s) across {file_count} file(s)")
        },
        symbols,
        result_count,
        file_count,
        error: None,
    })
}

fn project_symbol(symbol: Symbol, ignore: &dyn Gitignore) -> LspSymbol {
    let location = symbol.location.as_ref();
    LspSymbol {
        name: symbol.name,
        kind: Some(symbol.kind),
        path: location.and_then(|location| location.path.to_str().map(str::to_owned)),
        line: location.and_then(|location| location.position.map(|position| position.line + 1)),
        character: location
            .and_then(|location| location.position.map(|position| position.character + 1)),
        children: symbol
            .children
            .into_iter()
            .filter(|child| visible(child, ignore))
            .map(|child| project_symbol(child, ignore))
            .collect(),
    }
}

/// A symbol without a location stays; one with a location stays only when its
/// file is not ignored.
fn visible(symbol: &Symbol, ignore: &dyn Gitignore) -> bool {
    symbol
        .location
        .as_ref()
        .is_none_or(|location| !filter_locations(vec![location.clone()], ignore).is_empty())
}

fn count_symbols(symbols: &[LspSymbol]) -> usize {
    symbols
        .iter()
        .map(|symbol| 1 + count_symbols(&symbol.children))
        .sum()
}

fn call_items(operation: LspOperation, found: Option<Vec<CallHierarchyItem>>) -> Option<Output> {
    let found = found?;
    let result_count = found.len();
    let file_count = found
        .iter()
        .map(|item| item.location.path.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let symbols = found
        .into_iter()
        .map(|item| LspSymbol {
            name: item.name,
            kind: Some(item.kind),
            path: item.location.path.to_str().map(str::to_owned),
            line: item.location.position.map(|position| position.line + 1),
            character: item
                .location
                .position
                .map(|position| position.character + 1),
            children: Vec::new(),
        })
        .collect();
    Some(Output {
        operation,
        result: if result_count == 0 {
            "No call hierarchy item found at this position".into()
        } else {
            format!("{result_count} call hierarchy item(s) across {file_count} file(s)")
        },
        symbols,
        result_count,
        file_count,
        error: None,
    })
}

fn call_edges(operation: LspOperation, found: Option<Vec<CallEdge>>) -> Option<Output> {
    let found = found?;
    let items = found.into_iter().map(|edge| edge.item).collect::<Vec<_>>();
    let result_count = items.len();
    let file_count = items
        .iter()
        .map(|item| item.location.path.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let symbols = items
        .into_iter()
        .map(|item| LspSymbol {
            name: item.name,
            kind: Some(item.kind),
            path: item.location.path.to_str().map(str::to_owned),
            line: item.location.position.map(|position| position.line + 1),
            character: item
                .location
                .position
                .map(|position| position.character + 1),
            children: Vec::new(),
        })
        .collect();
    Some(Output {
        operation,
        result: if result_count == 0 {
            "No calls found".into()
        } else {
            format!("{result_count} call(s) across {file_count} file(s)")
        },
        symbols,
        result_count,
        file_count,
        error: None,
    })
}

/// Drop locations whose file the workspace ignores. Paths are checked in
/// batches of [`LSP_GITIGNORE_BATCH`].
fn filter_locations(locations: Vec<SymbolLocation>, ignore: &dyn Gitignore) -> Vec<SymbolLocation> {
    if locations.is_empty() {
        return locations;
    }
    let mut kept = Vec::with_capacity(locations.len());
    for batch in locations.chunks(LSP_GITIGNORE_BATCH) {
        let paths = batch
            .iter()
            .map(|location| location.path.clone())
            .collect::<Vec<_>>();
        let ignored = ignore.is_ignored(&paths);
        for (location, ignored) in batch
            .iter()
            .zip(ignored.into_iter().chain(std::iter::repeat(false)))
        {
            if !ignored {
                kept.push(location.clone());
            }
        }
    }
    kept
}

fn raw(output: Output) -> Result<ToolBodyOutput, ToolRuntimeError> {
    serde_json::to_value(output)
        .map(|value| ToolBodyOutput::Produced(ToolRawOutput::new(value)))
        .map_err(|_| ToolRuntimeError::Execution {
            detail: "LSP output serialization failed".into(),
        })
}

fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let output: Output =
        serde_json::from_value(raw.value().clone()).map_err(|_| ToolRuntimeError::Execution {
            detail: "LSP descriptor received invalid raw output".into(),
        })?;
    let content = match &output.error {
        Some(error) => error.clone(),
        None => render_result(&output),
    };
    Ok(ToolResult {
        content,
        structured: Some(serde_json::to_value(&output).map_err(|_| {
            ToolRuntimeError::Execution {
                detail: "LSP descriptor serialization failed".into(),
            }
        })?),
        truncated: false,
        is_error: output.error.is_some(),
    })
}

fn render_result(output: &Output) -> String {
    let mut text = format!("{}: {}", output.operation.as_str(), output.result);
    for symbol in &output.symbols {
        text.push('\n');
        text.push_str(&render_symbol(symbol, 0));
    }
    text
}

fn render_symbol(symbol: &LspSymbol, depth: usize) -> String {
    let indent = "  ".repeat(depth);
    let position = match (symbol.line, symbol.character) {
        (Some(line), Some(character)) => format!(":{line}:{character}"),
        _ => String::new(),
    };
    let path = symbol.path.as_deref().unwrap_or("");
    let kind = symbol.kind.as_deref().unwrap_or("");
    let mut text = format!("{indent}{} {kind} {path}{position}", symbol.name);
    for child in &symbol.children {
        text.push('\n');
        text.push_str(&render_symbol(child, depth + 1));
    }
    text
}

#[cfg(test)]
#[path = "../tests/unit/lsp.rs"]
mod tests;
