//! Rule frontmatter parsing and metadata-preserving merge.

use context_management_contracts::memory::{MemoryFrontmatterType, MemoryLayer};

/// Parsed rule frontmatter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedRuleFrontmatter {
    /// Memory kind.
    pub kind: Option<MemoryFrontmatterType>,
    /// Explicit memory layer.
    pub layer: Option<MemoryLayer>,
    /// One-line description.
    pub description: String,
    /// Conditional path globs.
    pub globs: Option<Vec<String>>,
}

impl ParsedRuleFrontmatter {
    /// Effective layer using the AR-RULES-02 fallback.
    pub fn effective_layer(&self) -> MemoryLayer {
        self.layer.unwrap_or(match self.kind {
            Some(MemoryFrontmatterType::User | MemoryFrontmatterType::Feedback) => {
                MemoryLayer::Persistent
            }
            _ => MemoryLayer::Dynamic,
        })
    }
}

fn frontmatter_block(text: &str) -> Result<Option<&str>, String> {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Ok(None);
    };
    if first.trim_end_matches('\r').trim() != "---" {
        return Ok(None);
    }
    let mut offsets = Vec::new();
    let mut offset = first.len() + 1;
    for line in lines.take(29_usize) {
        offsets.push(offset);
        offset += line.len() + 1;
        if line.trim_end_matches('\r').trim() == "---" {
            let end = offset - line.len() - 1 - if line.ends_with('\r') { 1 } else { 0 };
            let start = first.len() + 1;
            return Ok(text.get(start..end));
        }
    }
    let _ = offsets;
    Err("unterminated frontmatter".into())
}

/// Parse YAML frontmatter from the first 30 lines.
pub fn parse_frontmatter(text: &str) -> Result<ParsedRuleFrontmatter, String> {
    let Some(block) = frontmatter_block(text)? else {
        return Ok(ParsedRuleFrontmatter::default());
    };
    let value: serde_yaml::Value =
        serde_yaml::from_str(block).map_err(|error| error.to_string())?;
    let Some(map) = value.as_mapping() else {
        return Ok(ParsedRuleFrontmatter::default());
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
    Ok(ParsedRuleFrontmatter {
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
    let mut lines = text.lines();
    match lines.next() {
        Some(first) if first.trim_end_matches('\r').trim() == "---" => {
            let mut offset = first.len() + 1;
            for line in lines.take(30_usize) {
                offset += line.len() + 1;
                if line.trim_end_matches('\r').trim() == "---" {
                    return text.get(offset.min(text.len())..).unwrap_or("");
                }
            }
            text
        }
        _ => text,
    }
}

/// Remove HTML comments.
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

/// Processed rule content.
pub fn processed_content(text: &str) -> String {
    strip_html_comments(strip_frontmatter(text))
        .trim()
        .to_owned()
}

fn mapping_from_yaml(text: &str) -> Option<serde_yaml::Mapping> {
    let block = frontmatter_block(text).ok().flatten()?;
    let value: serde_yaml::Value = serde_yaml::from_str(block).ok()?;
    value.as_mapping().cloned()
}

/// Merge incoming content while preserving existing `type` and `layer`.
pub fn merge_preserving_metadata(existing: &str, incoming: &str) -> Result<String, String> {
    let existing_map = mapping_from_yaml(existing);
    let incoming_map = mapping_from_yaml(incoming);
    let Some(mut incoming_map) = incoming_map else {
        if let Some(existing_map) = existing_map
            && let Some(block) = render_frontmatter(&existing_map)
        {
            let body = processed_content(incoming);
            return Ok(format!("{block}\n{body}"));
        }
        return Ok(incoming.to_owned());
    };
    if let Some(existing_map) = existing_map {
        for key in ["type", "layer"] {
            let key_value = serde_yaml::Value::String(key.into());
            if let Some(value) = existing_map.get(&key_value) {
                incoming_map.insert(key_value, value.clone());
            }
        }
    }
    let Some(block) = render_frontmatter(&incoming_map) else {
        return Ok(incoming.to_owned());
    };
    let body = strip_frontmatter(incoming).trim();
    if body.is_empty() {
        Ok(block)
    } else {
        Ok(format!("{block}\n{body}\n"))
    }
}

fn render_frontmatter(map: &serde_yaml::Mapping) -> Option<String> {
    let yaml = serde_yaml::to_string(map).ok()?;
    Some(format!("---\n{}---", yaml.trim_end()))
}
