//! Raw data is materialized only by this concrete Grep descriptor.
use super::super::{GrepEngineOutput, GrepFileCount, GrepLine, failure, normalize};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};
use tool_execution_contracts::{ToolBodyOutput, ToolRawOutput, ToolResult, ToolRuntimeError};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    path: PathBuf,
    line_number: u64,
    text: String,
    truncated: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Count {
    path: PathBuf,
    matched_lines: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
enum Raw {
    Content {
        lines: Vec<Line>,
        truncated: bool,
    },
    Count {
        files: Vec<Count>,
        total_matches: u64,
        matched_files: usize,
        truncated: bool,
    },
    FilesWithMatches {
        paths: Vec<PathBuf>,
        truncated: bool,
    },
    Error {
        code: DomainError,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DomainError {
    InvalidInput,
}

/// The descriptor runs without the request context. Freeze the trusted root
/// with the result so concurrent calls never share path presentation state.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Captured {
    cwd: PathBuf,
    output: Raw,
}

pub(super) fn body_result(
    result: Result<GrepEngineOutput, ToolRuntimeError>,
    cwd: &Path,
) -> Result<ToolBodyOutput, ToolRuntimeError> {
    let raw = match result {
        Ok(GrepEngineOutput::Content { lines, truncated }) => Raw::Content {
            lines: lines
                .into_iter()
                .map(
                    |GrepLine {
                         path,
                         line_number,
                         text,
                         truncated,
                     }| Line {
                        path,
                        line_number,
                        text,
                        truncated,
                    },
                )
                .collect(),
            truncated,
        },
        Ok(GrepEngineOutput::Count {
            files,
            total_matches,
            matched_files,
            truncated,
        }) => Raw::Count {
            files: files
                .into_iter()
                .map(
                    |GrepFileCount {
                         path,
                         matched_lines,
                     }| Count {
                        path,
                        matched_lines,
                    },
                )
                .collect(),
            total_matches,
            matched_files,
            truncated,
        },
        Ok(GrepEngineOutput::Files { paths, truncated }) => {
            Raw::FilesWithMatches { paths, truncated }
        }
        Err(ToolRuntimeError::InvalidInput { .. }) => Raw::Error {
            code: DomainError::InvalidInput,
        },
        Err(error) => return Err(error),
    };
    Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
        serde_json::to_value(Captured {
            cwd: cwd.to_owned(),
            output: raw,
        })
        .map_err(|_| failure("invalid raw Grep output"))?,
    )))
}

fn same_component(a: Component<'_>, b: Component<'_>) -> bool {
    if cfg!(windows) {
        match (a.as_os_str().to_str(), b.as_os_str().to_str()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => a == b,
        }
    } else {
        a == b
    }
}

fn display_path(path: &Path, cwd: &Path) -> Result<String, ToolRuntimeError> {
    if path.as_os_str().is_empty() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(failure("invalid raw Grep path"));
    }
    let absolute = normalize(&if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    })?;
    let base: Vec<_> = cwd.components().collect();
    let parts: Vec<_> = absolute.components().collect();
    let shared = base
        .iter()
        .zip(&parts)
        .take_while(|(a, b)| same_component(**a, **b))
        .count();
    let relative = if shared == 0 {
        absolute
    } else {
        let mut relative = PathBuf::new();
        for _ in shared..base.len() {
            relative.push("..");
        }
        for part in &parts[shared..] {
            relative.push(part.as_os_str());
        }
        relative
    };
    let text = relative
        .to_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| failure("invalid raw Grep path"))?;
    Ok(if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    })
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).expect("string serialization")
}

pub(super) fn describe(raw: &ToolRawOutput) -> Result<ToolResult, ToolRuntimeError> {
    let Captured { cwd, mut output } = serde_json::from_value(raw.value().clone())
        .map_err(|_| failure("invalid raw Grep output"))?;
    let cwd = cwd.as_path();
    if !cwd.is_absolute() {
        return Err(failure("invalid Grep workspace"));
    }
    let (mut content, truncated, is_error) = match &mut output {
        Raw::Content { lines, truncated } => {
            let mut text = Vec::new();
            let mut seen = HashSet::new();
            for line in lines {
                if line.line_number == 0 || line.text.len() > 500 {
                    return Err(failure("invalid raw Grep content coordinates"));
                }
                let path = display_path(&line.path, cwd)?;
                if !seen.insert((path.clone(), line.line_number)) {
                    return Err(failure("duplicate described Grep content coordinates"));
                }
                line.path = PathBuf::from(&path);
                text.push(format!(
                    "{}:{}:{}{}",
                    quote(&path),
                    line.line_number,
                    quote(&line.text),
                    if line.truncated {
                        " [line truncated]"
                    } else {
                        ""
                    }
                ));
                *truncated |= line.truncated;
            }
            (text.join("\n"), *truncated, false)
        }
        Raw::Count {
            files,
            total_matches,
            matched_files,
            truncated,
        } => {
            let mut total = 0u64;
            let mut seen = HashSet::new();
            let mut text = Vec::new();
            for file in files.iter_mut() {
                if file.matched_lines == 0 {
                    return Err(failure("invalid raw Grep count entries"));
                }
                total = total
                    .checked_add(file.matched_lines)
                    .ok_or_else(|| failure("raw Grep count overflow"))?;
                let path = display_path(&file.path, cwd)?;
                if !seen.insert(path.clone()) {
                    return Err(failure("duplicate described Grep count entries"));
                }
                file.path = PathBuf::from(&path);
                text.push(format!("{}:{}", quote(&path), file.matched_lines));
            }
            if total != *total_matches || files.len() != *matched_files {
                return Err(failure("raw Grep count totals lost their file association"));
            }
            if !text.is_empty() {
                text.push(format!(
                    "{total_matches} matching lines in {matched_files} files."
                ));
            }
            (text.join("\n"), *truncated, false)
        }
        Raw::FilesWithMatches { paths, truncated } => {
            let mut seen = HashSet::new();
            let mut text = Vec::new();
            for path in paths {
                let display = display_path(path, cwd)?;
                if !seen.insert(display.clone()) {
                    return Err(failure("duplicate described Grep file"));
                }
                *path = PathBuf::from(&display);
                text.push(quote(&display));
            }
            (text.join("\n"), *truncated, false)
        }
        Raw::Error {
            code: DomainError::InvalidInput,
        } => ("Invalid Grep input or search root.".into(), false, true),
    };
    if content.is_empty() {
        content = "No matches found".into();
    }
    if truncated {
        content
            .push_str("\nResults truncated: additional results or line content may be available.");
    }
    Ok(ToolResult {
        content,
        structured: Some(
            serde_json::to_value(output).map_err(|_| failure("invalid described Grep output"))?,
        ),
        truncated,
        is_error,
    })
}
