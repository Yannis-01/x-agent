//! Frontmatter parsing and content processing for global memory files.

use context_management_contracts::memory::{MemoryFrontmatterType, MemoryLayer};

/// Parsed frontmatter subset used by global memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedGlobalFrontmatter {
    /// Memory kind.
    pub kind: Option<MemoryFrontmatterType>,
    /// Explicit memory layer.
    pub layer: Option<MemoryLayer>,
    /// One-line description.
    pub description: String,
    /// Conditional path globs.
    pub globs: Option<Vec<String>>,
}

/// Parse YAML frontmatter from the first 30 lines.
pub fn parse_frontmatter(text: &str) -> Result<ParsedGlobalFrontmatter, String> {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Ok(ParsedGlobalFrontmatter::default());
    };
    if first.trim_end_matches('\r').trim() != "---" {
        return Ok(ParsedGlobalFrontmatter::default());
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines.take(29_usize) {
        if line.trim_end_matches('\r').trim() == "---" {
            closed = true;
            break;
        }
        yaml.push_str(line.trim_end_matches('\r'));
        yaml.push('\n');
    }
    if !closed {
        return Err("unterminated frontmatter".into());
    }
    let value: serde_yaml::Value =
        serde_yaml::from_str(&yaml).map_err(|error| error.to_string())?;
    let Some(map) = value.as_mapping() else {
        return Ok(ParsedGlobalFrontmatter::default());
    };
    let get = |key: &str| map.get(serde_yaml::Value::String(key.into()));
    let kind = get("type")
        .and_then(serde_yaml::Value::as_str)
        .and_then(MemoryFrontmatterType::parse);
    let layer = get("layer")
        .and_then(serde_yaml::Value::as_str)
        .and_then(MemoryLayer::parse);
    let description = get("description")
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let globs = get("paths").or_else(|| get("globs")).and_then(parse_globs);
    Ok(ParsedGlobalFrontmatter {
        kind,
        layer,
        description,
        globs,
    })
}

fn parse_globs(value: &serde_yaml::Value) -> Option<Vec<String>> {
    match value {
        serde_yaml::Value::String(single) if !single.trim().is_empty() => {
            Some(vec![single.trim().to_owned()])
        }
        serde_yaml::Value::Sequence(items) => {
            let values: Vec<String> = items
                .iter()
                .filter_map(|item| item.as_str().map(str::trim).map(str::to_owned))
                .filter(|item| !item.is_empty())
                .collect();
            (!values.is_empty()).then_some(values)
        }
        _ => None,
    }
}

/// Body after frontmatter.
pub fn strip_frontmatter(text: &str) -> &str {
    let mut lines = text.split_inclusive('\n');
    match lines.next() {
        Some(first) if first.trim_end_matches(['\r', '\n']).trim() == "---" => {
            let mut offset = first.len();
            for line in lines.take(30_usize) {
                offset += line.len();
                if line.trim_end_matches(['\r', '\n']).trim() == "---" {
                    return text.get(offset.min(text.len())..).unwrap_or("");
                }
            }
            text
        }
        _ => text,
    }
}

/// Remove HTML comments from Markdown content.
pub fn strip_html_comments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 4_usize..];
        match after.find("-->") {
            Some(end) => rest = &after[end + 3_usize..],
            None => return output,
        }
    }
    output.push_str(rest);
    output
}

/// Processed content without frontmatter or HTML comments.
pub fn processed_content(text: &str) -> String {
    strip_html_comments(strip_frontmatter(text))
        .trim()
        .to_owned()
}
