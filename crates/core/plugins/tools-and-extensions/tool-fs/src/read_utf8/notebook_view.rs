//! Render a Jupyter notebook as the text a model reads.
//!
//! The layout follows the reference implementation: every cell is wrapped in
//! `<cell id="...">` tags, non-code cells carry a `<cell_type>` tag and code
//! cells in a language other than Python carry a `<language>` tag. Outputs
//! follow the cell source. Image outputs cannot reach the model yet, so each
//! one is replaced by a note naming its media type. Blocks are joined by one
//! newline, as the reference does when it merges adjacent text blocks.

use super::{Output, READ_BYTE_LIMIT};
use serde_json::Value;

/// Per-cell outputs above this size are replaced by a hint, as in the reference.
const LARGE_OUTPUT_THRESHOLD: usize = 10_000;
/// One output above this size is cut short, as shell output is in the reference.
const MAX_OUTPUT_LENGTH: usize = 30_000;

/// The file is not a notebook: either not JSON or without a `cells` array.
#[derive(Debug)]
pub(super) struct NotANotebook;

/// Parse `text` as a notebook and render it. The second item is the text used
/// for the session's content fingerprint, or `None` when the notebook was too
/// large to fingerprint.
pub(super) fn notebook_view(text: &str) -> Result<(Output, Option<String>), NotANotebook> {
    let document: Value = serde_json::from_str(text).map_err(|_| NotANotebook)?;
    let cells = document
        .get("cells")
        .and_then(Value::as_array)
        .ok_or(NotANotebook)?;
    let language = document
        .pointer("/metadata/language_info/name")
        .and_then(Value::as_str)
        .unwrap_or("python");
    let mut blocks: Vec<String> = Vec::new();
    for (index, cell) in cells.iter().enumerate() {
        render_cell(&mut blocks, cell, index, language);
    }
    let content = blocks.join("\n");
    let fingerprint = (content.len() <= READ_BYTE_LIMIT).then(|| content.clone());
    Ok((
        Output {
            content,
            offset: 1,
            lines_read: 0,
            next_offset: 1,
            error: None,
        },
        fingerprint,
    ))
}

fn render_cell(blocks: &mut Vec<String>, cell: &Value, index: usize, language: &str) {
    let cell_type = cell.get("cell_type").and_then(Value::as_str).unwrap_or("");
    let id = cell
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("cell-{index}"));
    let source = text_of(cell.get("source"));
    let mut tags = String::new();
    if cell_type != "code" {
        tags.push_str(&format!("<cell_type>{cell_type}</cell_type>"));
    } else if language != "python" {
        tags.push_str(&format!("<language>{language}</language>"));
    }
    blocks.push(format!(
        "<cell id=\"{id}\">{tags}{source}</cell id=\"{id}\">"
    ));
    if cell_type != "code" {
        return;
    }
    let Some(outputs) = cell.get("outputs").and_then(Value::as_array) else {
        return;
    };
    let rendered: Vec<OutputBlock> = outputs.iter().filter_map(render_output).collect();
    let size: usize = rendered.iter().map(OutputBlock::size).sum();
    if size > LARGE_OUTPUT_THRESHOLD {
        blocks.push(format!(
            "Outputs are too large to include. Use Bash with: cat <notebook_path> | jq '.cells[{index}].outputs'"
        ));
        return;
    }
    for output in rendered {
        if let Some(text) = output.text {
            blocks.push(text);
        }
        if let Some(note) = output.image_note {
            blocks.push(note);
        }
    }
}

/// One output holds at most one text and one image; each becomes its own block.
struct OutputBlock {
    text: Option<String>,
    image_note: Option<String>,
}

impl OutputBlock {
    fn size(&self) -> usize {
        self.text.as_ref().map_or(0, String::len) + self.image_note.as_ref().map_or(0, String::len)
    }
}

fn render_output(output: &Value) -> Option<OutputBlock> {
    let kind = output
        .get("output_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let data = output.get("data");
    let text = match kind {
        "stream" => text_of(output.get("text")),
        "execute_result" | "display_data" => text_of(data.and_then(|data| data.get("text/plain"))),
        "error" => {
            let name = output.get("ename").and_then(Value::as_str).unwrap_or("");
            let value = output.get("evalue").and_then(Value::as_str).unwrap_or("");
            let trace = output
                .get("traceback")
                .and_then(Value::as_array)
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            format!("{name}: {value}\n{trace}")
        }
        _ => String::new(),
    };
    let text = clip(text);
    let image_note = data.and_then(|data| {
        ["image/png", "image/jpeg"]
            .iter()
            .find(|mime| data.get(*mime).is_some())
            .map(|mime| format!("[image {mime} omitted]"))
    });
    if text.is_empty() && image_note.is_none() {
        return None;
    }
    Some(OutputBlock {
        text: (!text.is_empty()).then_some(text),
        image_note,
    })
}

/// Cut a long output and say how much was dropped, as shell output is cut.
fn clip(text: String) -> String {
    if text.chars().count() <= MAX_OUTPUT_LENGTH {
        return text;
    }
    let head: String = text.chars().take(MAX_OUTPUT_LENGTH).collect();
    let remaining = text
        .chars()
        .skip(MAX_OUTPUT_LENGTH)
        .filter(|c| *c == '\n')
        .count()
        + 1;
    format!("{head}\n\n... [{remaining} lines truncated] ...")
}

/// nbformat stores source and stream text either as one string or as a list of lines.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/read_utf8/notebook_view.rs"]
mod tests;
