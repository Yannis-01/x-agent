use super::{GrepLine, failure, normalize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tool_execution_contracts::ToolRuntimeError;
pub(super) struct Row {
    pub line: GrepLine,
    pub absolute: PathBuf,
}
fn path(data: &Value) -> Result<PathBuf, ToolRuntimeError> {
    let text = data
        .get("path")
        .and_then(|p| p.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| failure("search record has no UTF-8 path"))?;
    if text.is_empty() || text.contains('\0') {
        return Err(failure("search record has invalid path"));
    }
    Ok(PathBuf::from(text))
}
pub(super) fn parse(bytes: &[u8], cwd: &Path) -> Result<Vec<Row>, ToolRuntimeError> {
    let text = std::str::from_utf8(bytes).map_err(|_| failure("search JSON is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(failure("search JSON lacks its complete terminal record"));
    }
    let mut rows = Vec::new();
    let mut current: Option<PathBuf> = None;
    let mut summary = false;
    for line in text.lines() {
        if summary || line.is_empty() {
            return Err(failure("search JSON contains trailing or empty records"));
        }
        let record: Value =
            serde_json::from_str(line).map_err(|_| failure("malformed search JSON"))?;
        let data = record
            .get("data")
            .filter(|v| v.is_object())
            .ok_or_else(|| failure("search record has no data"))?;
        match record.get("type").and_then(Value::as_str) {
            Some("begin") => {
                if current.is_some() {
                    return Err(failure("overlapping search file records"));
                }
                current = Some(path(data)?);
            }
            Some("match") => {
                let path = path(data)?;
                if current.as_ref() != Some(&path) {
                    return Err(failure("search match is outside its file record"));
                }
                let number = data
                    .get("line_number")
                    .and_then(Value::as_u64)
                    .filter(|n| *n > 0)
                    .ok_or_else(|| failure("invalid search line number"))?;
                let lines = data
                    .get("lines")
                    .ok_or_else(|| failure("search match has no line"))?;
                let raw = if let Some(text) = lines.get("text").and_then(Value::as_str) {
                    let text = text.strip_suffix('\n').unwrap_or(text);
                    text.strip_suffix('\r').unwrap_or(text)
                } else if lines.get("bytes").and_then(Value::as_str).is_some() {
                    "(line is not valid UTF-8)"
                } else {
                    return Err(failure("search match has no line text or bytes"));
                };
                let mut end = raw.len().min(500);
                while !raw.is_char_boundary(end) {
                    end -= 1;
                }
                let absolute = normalize(&if path.is_absolute() {
                    path.clone()
                } else {
                    cwd.join(&path)
                })?;
                rows.push(Row {
                    line: GrepLine {
                        path,
                        line_number: number,
                        text: raw[..end].into(),
                        truncated: end < raw.len(),
                    },
                    absolute,
                });
            }
            Some("end") => {
                if current.as_ref() != Some(&path(data)?) {
                    return Err(failure("search end is outside its file record"));
                }
                current = None;
            }
            Some("summary") => {
                if current.is_some() {
                    return Err(failure("search ended before its file records"));
                }
                summary = true;
            }
            _ => return Err(failure("unknown search JSON record")),
        }
    }
    if !summary {
        return Err(failure("search JSON has no complete summary"));
    }
    Ok(rows)
}

#[cfg(test)]
#[path = "../../tests/unit/grep/parser.rs"]
mod tests;
