//! `---` frontmatter extraction and the small accessor used by both plugins.
//!
//! Only `name` and `description` are part of this delivery. Unknown fields are
//! parsed as YAML but ignored, so later additions do not change the file
//! format or the loader entry points.

use crate::{AssetError, DEFAULT_MAX_FILE_BYTES};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frontmatter {
    pub values: BTreeMap<String, serde_yaml::Value>,
    pub body: String,
}

impl Frontmatter {
    pub fn text(&self, key: &str) -> Option<&str> {
        self.values.get(key).and_then(|value| match value {
            serde_yaml::Value::String(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
    }

    /// Read a scalar as an owned string. Unlike [`text`] this also accepts
    /// numbers and booleans, because authors write `version: 2` about as often
    /// as `version: "2"`. Empty scalars are treated as absent.
    pub fn scalar(&self, key: &str) -> Option<String> {
        self.values.get(key).and_then(|value| match value {
            serde_yaml::Value::String(text) if !text.trim().is_empty() => {
                Some(text.trim().to_owned())
            }
            serde_yaml::Value::Number(number) => Some(number.to_string()),
            serde_yaml::Value::Bool(flag) => Some(flag.to_string()),
            _ => None,
        })
    }
}

/// Parse the leading `---` block. A missing block is a normal, recoverable
/// skip; malformed YAML is reported with the parser error.
pub fn parse_frontmatter(raw: &str) -> Result<Frontmatter, AssetError> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines = raw.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return Err(AssetError::MissingFrontmatter);
    };
    if first.trim_end_matches(['\r', '\n']).trim() != "---" {
        return Err(AssetError::MissingFrontmatter);
    }

    let start = first.len();
    let mut offset = start;
    let mut closing = None;
    for line in lines {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']).trim() == "---" {
            closing = Some(offset - line.len());
            break;
        }
    }
    let Some(end) = closing else {
        return Err(AssetError::MissingFrontmatter);
    };

    let yaml = &raw[start..end];
    // An empty block (`---\n---`) is a valid file with no metadata; treat it
    // as an empty mapping rather than a parse failure.
    let values = if yaml.trim().is_empty() {
        BTreeMap::new()
    } else {
        let parsed: serde_yaml::Value =
            serde_yaml::from_str(yaml).map_err(AssetError::InvalidFrontmatter)?;
        let serde_yaml::Value::Mapping(mapping) = parsed else {
            return Err(AssetError::MissingFrontmatter);
        };
        mapping
            .into_iter()
            .filter_map(|(key, value)| match key {
                serde_yaml::Value::String(key) => Some((key, value)),
                _ => None,
            })
            .collect()
    };
    let body = raw[end..]
        .split_once('\n')
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    Ok(Frontmatter { values, body })
}

/// Read at most `max_bytes` and parse the frontmatter. Oversized files are
/// rejected before allocation grows with attacker-controlled content.
pub fn read_frontmatter_file(path: &Path, max_bytes: usize) -> Result<Frontmatter, AssetError> {
    let max_bytes = max_bytes.clamp(1, DEFAULT_MAX_FILE_BYTES);
    let metadata = fs::metadata(path).map_err(AssetError::Io)?;
    if metadata.len() > max_bytes as u64 {
        return Err(AssetError::TooLarge);
    }
    let bytes = fs::read(path).map_err(AssetError::Io)?;
    if bytes.len() > max_bytes {
        return Err(AssetError::TooLarge);
    }
    let text = String::from_utf8(bytes).map_err(|_| AssetError::InvalidText)?;
    parse_frontmatter(&text)
}
