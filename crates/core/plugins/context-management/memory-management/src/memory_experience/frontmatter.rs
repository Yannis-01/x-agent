//! Experience frontmatter parsing and index entry construction.

use std::time::{SystemTime, UNIX_EPOCH};

use context_management_contracts::memory::{
    ExperienceCategory, ExperienceIndexEntry, ExperienceNature, TierLevel,
};

use crate::memory_experience::constants::EXPERIENCE_FRONTMATTER_FIELDS;

/// Parsed experience frontmatter.
#[derive(Debug, Clone, Default)]
pub struct ParsedExperience {
    /// Raw frontmatter `type`.
    pub kind: Option<String>,
    /// Title (`title` or `name`).
    pub title: String,
    /// Description.
    pub description: String,
    /// Category.
    pub category: Option<ExperienceCategory>,
    /// Nature.
    pub nature: Option<ExperienceNature>,
    /// Tier.
    pub tier: Option<TierLevel>,
    /// Quality score (`qualityScore` or `quality_score`).
    pub quality_score: Option<f64>,
    /// Keywords.
    pub keywords: Vec<String>,
    /// Problem patterns.
    pub problem_patterns: Vec<String>,
    /// Raw updated at value.
    pub updated_at: Option<serde_json::Value>,
    /// Unknown (non-whitelisted) fields.
    pub unknown_fields: Vec<String>,
}

/// Current epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_u64)
}

fn split_frontmatter(text: &str) -> Result<Option<&str>, String> {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Ok(None);
    };
    if first.trim_end_matches('\r').trim() != "---" {
        return Ok(None);
    }
    let start = first.len() + 1_usize;
    let mut offset = start;
    for line in lines.take(199_usize) {
        offset += line.len() + 1_usize;
        if line.trim_end_matches('\r').trim() == "---" {
            let end = offset - line.len() - 1_usize - usize::from(line.ends_with('\r'));
            return Ok(text.get(start..end));
        }
    }
    Err("unterminated frontmatter".into())
}

/// Body after frontmatter.
pub fn strip_frontmatter(text: &str) -> &str {
    let mut lines = text.lines();
    match lines.next() {
        Some(first) if first.trim_end_matches('\r').trim() == "---" => {
            let mut offset = first.len() + 1_usize;
            for line in lines.take(200_usize) {
                offset += line.len() + 1_usize;
                if line.trim_end_matches('\r').trim() == "---" {
                    return text.get(offset.min(text.len())..).unwrap_or("");
                }
            }
            text
        }
        _ => text,
    }
}

fn string_list(value: Option<&serde_yaml::Value>) -> Vec<String> {
    match value {
        Some(serde_yaml::Value::Sequence(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::trim).map(str::to_owned))
            .filter(|item| !item.is_empty())
            .collect(),
        Some(serde_yaml::Value::String(single)) => single
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// Parse experience frontmatter.
pub fn parse_experience_frontmatter(text: &str) -> Result<ParsedExperience, String> {
    let Some(block) = split_frontmatter(text)? else {
        return Ok(ParsedExperience::default());
    };
    let value: serde_yaml::Value =
        serde_yaml::from_str(block).map_err(|error| error.to_string())?;
    let Some(map) = value.as_mapping() else {
        return Ok(ParsedExperience::default());
    };
    let get = |key: &str| map.get(serde_yaml::Value::String(key.into()));
    let unknown_fields: Vec<String> = map
        .keys()
        .filter_map(|key| key.as_str())
        .filter(|key| !EXPERIENCE_FRONTMATTER_FIELDS.contains(key))
        .map(str::to_owned)
        .collect();
    let kind = get("type")
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .map(str::to_owned);
    let title = get("title")
        .or_else(|| get("name"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let description = get("description")
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let category = get("category")
        .and_then(serde_yaml::Value::as_str)
        .and_then(ExperienceCategory::parse);
    let nature = get("nature")
        .and_then(serde_yaml::Value::as_str)
        .and_then(ExperienceNature::parse);
    let tier = get("tier")
        .and_then(serde_yaml::Value::as_str)
        .and_then(TierLevel::parse);
    let quality_score = get("qualityScore")
        .or_else(|| get("quality_score"))
        .and_then(serde_yaml::Value::as_f64);
    let keywords = string_list(get("keywords"));
    let problem_patterns = string_list(get("problemPatterns").or_else(|| get("problem_patterns")));
    let updated_at = get("updated_at").or_else(|| get("updatedAt")).map(|value| {
        serde_json::to_value(value_as_json_like(value)).unwrap_or(serde_json::Value::Null)
    });
    Ok(ParsedExperience {
        kind,
        title,
        description,
        category,
        nature,
        tier,
        quality_score,
        keywords,
        problem_patterns,
        updated_at,
        unknown_fields,
    })
}

fn value_as_json_like(value: &serde_yaml::Value) -> serde_json::Value {
    match value {
        serde_yaml::Value::String(text) => serde_json::Value::String(text.clone()),
        serde_yaml::Value::Number(number) => number
            .as_i64()
            .map(serde_json::Value::from)
            .or_else(|| number.as_u64().map(serde_json::Value::from))
            .or_else(|| number.as_f64().map(serde_json::Value::from))
            .unwrap_or(serde_json::Value::Null),
        serde_yaml::Value::Bool(value) => serde_json::Value::Bool(*value),
        _ => serde_json::Value::Null,
    }
}

/// Construct a strict V2 index entry; returns `None` when required fields are missing.
pub fn build_v2_entry(filename: &str, text: &str) -> Option<ExperienceIndexEntry> {
    let parsed = parse_experience_frontmatter(text).ok()?;
    let is_experience = parsed
        .kind
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("experience"));
    if !is_experience {
        return None;
    }
    let category = parsed.category?;
    let nature = parsed.nature?;
    let tier = parsed.tier?;
    let title = if parsed.title.is_empty() {
        filename.trim_end_matches(".md").to_owned()
    } else {
        parsed.title
    };
    Some(ExperienceIndexEntry {
        filename: filename.to_owned(),
        title,
        category,
        nature,
        tier,
        quality_score: parsed.quality_score.unwrap_or(0.0_f64),
        keywords: parsed.keywords,
        problem_patterns: parsed.problem_patterns,
        updated_at: serde_json::Value::from(now_ms()),
        low_quality_recall_count: 0_u32,
        positive_feedback: false,
    })
}

/// Construct a legacy index entry (no type check; tier defaults to B).
pub fn build_legacy_entry(
    filename: &str,
    text: &str,
    mtime_ms: i64,
) -> Option<ExperienceIndexEntry> {
    let parsed = parse_experience_frontmatter(text).ok()?;
    let title = if parsed.title.is_empty() {
        filename.trim_end_matches(".md").to_owned()
    } else {
        parsed.title
    };
    let updated_at = match parsed.updated_at {
        Some(value) if value.is_string() => value,
        Some(value) if !value.is_null() => serde_json::Value::String(value.to_string()),
        _ => serde_json::Value::String(mtime_ms.to_string()),
    };
    Some(ExperienceIndexEntry {
        filename: filename.to_owned(),
        title,
        category: parsed.category.unwrap_or(ExperienceCategory::Workflow),
        nature: parsed.nature.unwrap_or(ExperienceNature::Technique),
        tier: parsed.tier.unwrap_or(TierLevel::B),
        quality_score: parsed.quality_score.unwrap_or(0.0_f64),
        keywords: parsed.keywords,
        problem_patterns: parsed.problem_patterns,
        updated_at,
        low_quality_recall_count: 0_u32,
        positive_feedback: false,
    })
}
