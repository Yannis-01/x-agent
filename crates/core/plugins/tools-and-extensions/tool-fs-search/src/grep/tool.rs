//! The selected five-field model contract and its concrete output descriptor.
mod presentation;
use super::{GrepEngine, GrepEngineOptions, GrepMode, GrepPage, GrepQuery, invalid, normalize};
use cordis_plugin_sdk::GenerationCancellation;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
#[cfg(windows)]
use std::path::Component;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tool_execution_contracts::*;

pub const GREP_TOOL_NAME: &str = "Grep";
const GREP_DESCRIPTION: &str = "A powerful search tool built on ripgrep.\n\
Usage:\n\
- For search tasks, Grep should ALWAYS be used. `grep` or `rg` must NEVER be \
invoked as a Bash command. The Grep tool has been optimized for correct \
permissions and access.\n\
- Full regex syntax is supported (for example \"log.*Error\" or \"function\\s+\\w+\")\n\
- Output modes: \"content\" displays matching lines, \"files_with_matches\" displays \
only file paths, \"count\" displays match counts per file. mode is required\n\
- pattern, path and mode are required. Paths are resolved from the trusted \
working directory\n\
- Results are paginated: head_limit defaults to 250 (0 means unlimited) and offset \
defaults to 0. Use the offset to read further pages of a large result\n\
- Pattern syntax: built on ripgrep (not grep). Literal braces need escaping: use \
\"interface\\{\\}\" to find \"interface{}\" in Go code\n\
- Patterns are matched within single lines only; multi-line matching is not \
supported";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Content,
    Count,
    FilesWithMatches,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    pattern: String,
    path: String,
    mode: Mode,
    #[serde(default, deserialize_with = "pagination")]
    head_limit: Option<u32>,
    #[serde(default, deserialize_with = "pagination")]
    offset: Option<u32>,
}

fn pagination<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u32>, D::Error> {
    let value = Value::deserialize(input)?;
    let integer = value
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .or_else(|| {
            value
                .as_f64()
                .filter(|value| {
                    value.is_finite()
                        && *value >= 0.0
                        && *value <= u32::MAX as f64
                        && value.fract() == 0.0
                })
                .map(|value| value as u32)
        });
    integer.map(Some).ok_or_else(|| {
        serde::de::Error::custom(
            "pagination must be a nonnegative integer no greater than u32::MAX",
        )
    })
}

fn parse(value: &Value) -> Result<Input, ToolRuntimeError> {
    for key in ["head_limit", "offset"] {
        if value.get(key).is_some_and(Value::is_null) {
            return Err(invalid(
                "pagination must be a nonnegative integer when provided",
            ));
        }
    }
    let input: Input = serde_json::from_value(value.clone()).map_err(|_| {
        invalid("expected pattern/path/mode and optional integer head_limit/offset only")
    })?;
    if input.pattern.is_empty()
        || input.pattern.contains('\0')
        || input.path.trim().is_empty()
        || input.path.contains('\0')
    {
        return Err(invalid("pattern and path must be nonempty and NUL-free"));
    }
    Ok(input)
}

pub(crate) fn prepare(
    value: Value,
    options: &GrepEngineOptions,
) -> Result<Value, ToolRuntimeError> {
    let input = parse(&value)?;
    let path = Path::new(&input.path);
    if path.has_root() && !path.is_absolute() {
        return Err(invalid("path must have an unambiguous absolute root"));
    }
    #[cfg(windows)]
    if matches!(path.components().next(), Some(Component::Prefix(_))) && !path.is_absolute() {
        return Err(invalid("drive-relative paths are ambiguous"));
    }
    let path = normalize(&if path.is_absolute() {
        path.to_owned()
    } else {
        options.main_cwd.join(path)
    })?;
    let mode = match input.mode {
        Mode::Content => "content",
        Mode::Count => "count",
        Mode::FilesWithMatches => "files_with_matches",
    };
    let prepared = json!({
        "pattern": input.pattern,
        "path": path.to_str().ok_or_else(|| invalid("search path is not UTF-8"))?,
        "mode": mode,
        "head_limit": input.head_limit.unwrap_or(250),
        "offset": input.offset.unwrap_or(0),
    });
    validate(&prepared, options)?;
    Ok(prepared)
}

fn validate(value: &Value, options: &GrepEngineOptions) -> Result<(), ToolRuntimeError> {
    let input = parse(value)?;
    let path = Path::new(&input.path);
    if normalize(path)? != path
        || input.head_limit.is_none()
        || input.offset.is_none()
        || input
            .pattern
            .len()
            .checked_add(input.path.len())
            .is_none_or(|size| size > options.max_input_bytes.get())
    {
        return Err(invalid(
            "effective input must have an absolute normalized path and explicit bounded pagination",
        ));
    }
    Ok(())
}

pub(crate) fn definition(
    engine: GrepEngine,
    generation: GenerationCancellation,
    rewrite: ToolInputRewriteRegistration,
    required_before: Vec<ToolPolicyId>,
    guards: Vec<ToolGuard>,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let options = engine.options.clone();
    let validating = options.clone();
    let definition = ToolDefinition::new(
        ToolName::new(GREP_TOOL_NAME)?,
        GREP_DESCRIPTION,
        json!({"type":"object","properties":{
            "pattern":{"type":"string","minLength":1},
            "path":{"type":"string","minLength":1},
            "mode":{"type":"string","enum":["content","count","files_with_matches"]},
            "head_limit":{"type":"integer","description":"Nonnegative integer through 4294967295; default 250, 0 means unlimited."},
            "offset":{"type":"integer","description":"Nonnegative integer through 4294967295; default 0."}
        },"required":["pattern","path","mode"],"additionalProperties":false}),
        vec![], Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
        Arc::new(move |execution| {
            let (mut engine, generation) = (engine.clone(), generation.clone());
            let origin = tool_execution_contracts::ToolCallOrigin::from_context(execution.prepared().context().request());
            if let Some(path) = crate::plugin::workspace_path(&origin) {
                engine.options.main_cwd = path.to_owned();
            }
            Box::pin(async move {
                let input = parse(execution.prepared().effective_arguments())?;
                let page = GrepPage {
                    head_limit: input.head_limit.ok_or_else(|| invalid("missing frozen head_limit"))?,
                    offset: input.offset.ok_or_else(|| invalid("missing frozen offset"))?,
                };
                let query = GrepQuery {
                    pattern: input.pattern,
                    path: PathBuf::from(input.path),
                    mode: match input.mode { Mode::Content => GrepMode::Content(page), Mode::Count => GrepMode::Count(page), Mode::FilesWithMatches => GrepMode::FilesWithMatches(page) },
                };
                presentation::body_result(engine.execute(query, execution.prepared().context(), &generation).await, &engine.options.main_cwd)
            })
        }),
        Arc::new(presentation::describe),
    )?.with_effect(ToolEffect::ReadOnly)
        .with_subject_path(Arc::new(|value| {
            value
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }))
        .with_required_rewrites(vec![rewrite])
      .with_required_before(required_before)
      .with_validate_input(Arc::new(move |value| validate(value, &validating)));
    Ok(guards
        .into_iter()
        .fold(definition, |definition, guard| definition.with_guard(guard)))
}

#[cfg(test)]
#[path = "../../tests/unit/grep/tool.rs"]
mod tests;
