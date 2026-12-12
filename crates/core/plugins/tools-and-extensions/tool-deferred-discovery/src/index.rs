//! Field-weighted TF retrieval over deferred tool presentation data.
//!
//! Each entry is a weighted bag-of-tokens vector over four fields (name,
//! search hint, description, schema text). Both the entry and the query are
//! lnc-normalized (log term frequency, unit length, no IDF) and compared by
//! cosine similarity. An exact name or MCP prefix match floors the score so a
//! known target is never buried under a fuzzy keyword hit.

use std::collections::HashMap;

pub const FIELD_WEIGHT_NAME: f32 = 3.0;
pub const FIELD_WEIGHT_SEARCH_HINT: f32 = 2.5;
pub const FIELD_WEIGHT_DESCRIPTION: f32 = 1.0;
pub const FIELD_WEIGHT_SCHEMA: f32 = 0.5;
pub const DEFAULT_MIN_SCORE: f32 = 0.1;
pub const EXACT_MATCH_FLOOR: f32 = 0.75;

/// One searchable deferred tool.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexEntry {
    pub name: String,
    pub description: String,
    pub search_hint: Option<String>,
    /// The complete input schema, returned verbatim with every hit.
    pub schema: serde_json::Value,
    pub schema_text: String,
}

/// A scored hit.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    pub score: f32,
}

/// Tokenizes ASCII words, camel-case segments, dotted MCP segments and CJK
/// characters. Lower-cases everything; CJK characters are single-character
/// tokens because CJK text has no reliable word boundaries.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut previous_is_upper = false;
    for character in text.chars() {
        let lower = character.to_lowercase().next().unwrap_or(character);
        let is_ascii_alphanumeric = character.is_ascii_alphanumeric();
        let is_cjk = ('\u{4E00}'..='\u{9FFF}').contains(&character)
            || ('\u{3040}'..='\u{30FF}').contains(&character)
            || ('\u{AC00}'..='\u{D7AF}').contains(&character);
        if is_cjk {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            tokens.push(lower.to_string());
            previous_is_upper = false;
            continue;
        }
        if is_ascii_alphanumeric {
            // Split camelCase and PascalCase into separate tokens.
            if character.is_ascii_uppercase() && !previous_is_upper && !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            current.push(lower);
            previous_is_upper = character.is_ascii_uppercase();
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
            previous_is_upper = false;
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_cjk_token(token: &str) -> bool {
    token.chars().any(is_cjk_char)
}

fn is_cjk_char(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3040}'..='\u{30FF}').contains(&c)
}

/// Weighted term-frequency vector before normalization.
fn weighted_vector(fields: &[(f32, &str)]) -> HashMap<String, f32> {
    let mut vector: HashMap<String, f32> = HashMap::new();
    for (weight, text) in fields {
        for token in tokenize(text) {
            *vector.entry(token).or_insert(0.0) += weight;
        }
    }
    // lnc: logarithmic term frequency (1 + log2(tf)) and unit length.
    for value in vector.values_mut() {
        *value = 1.0 + value.log2();
    }
    let length = vector.values().map(|v| v * v).sum::<f32>().sqrt();
    if length > 0.0 {
        for value in vector.values_mut() {
            *value /= length;
        }
    }
    vector
}

fn entry_vector(entry: &IndexEntry) -> HashMap<String, f32> {
    weighted_vector(&[
        (FIELD_WEIGHT_NAME, &entry.name),
        (
            FIELD_WEIGHT_SEARCH_HINT,
            entry.search_hint.as_deref().unwrap_or_default(),
        ),
        (FIELD_WEIGHT_DESCRIPTION, &entry.description),
        (FIELD_WEIGHT_SCHEMA, &entry.schema_text),
    ])
}

fn query_vector(query: &str) -> HashMap<String, f32> {
    weighted_vector(&[(1.0, query)])
}

fn cosine(left: &HashMap<String, f32>, right: &HashMap<String, f32>) -> f32 {
    left.iter()
        .filter_map(|(token, value)| right.get(token).map(|other| value * other))
        .sum()
}

/// Parsed retrieval request.
#[derive(Clone, Debug, PartialEq)]
pub enum Query {
    /// `select:<name>` picks one exact name without similarity scoring.
    Select(String),
    /// `discover:<name>` is an explicit discovery; the minimum score is skipped.
    Discover(String),
    /// Plain keywords, with every `+word` required to appear.
    Keywords {
        terms: Vec<String>,
        required: Vec<String>,
    },
}

impl Query {
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        if let Some(name) = raw.strip_prefix("select:") {
            return Self::Select(name.trim().to_owned());
        }
        if let Some(name) = raw.strip_prefix("discover:") {
            return Self::Discover(name.trim().to_owned());
        }
        let terms = tokenize(raw);
        let mut required = Vec::new();
        for word in raw.split_whitespace() {
            if let Some(required_word) = word.strip_prefix('+') {
                required.extend(tokenize(required_word));
            }
        }
        Self::Keywords { terms, required }
    }
}

/// A searchable snapshot of all deferred tools.
#[derive(Clone, Debug, Default)]
pub struct ToolIndex {
    entries: Vec<(IndexEntry, HashMap<String, f32>)>,
}

impl ToolIndex {
    pub fn new(entries: Vec<IndexEntry>) -> Self {
        Self {
            entries: entries
                .into_iter()
                .map(|entry| {
                    let vector = entry_vector(&entry);
                    (entry, vector)
                })
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(entry, _)| entry.name.as_str())
    }

    /// Exact name lookup used by `select:` and by explicit discovery.
    pub fn find(&self, name: &str) -> Option<&IndexEntry> {
        self.entries
            .iter()
            .map(|(entry, _)| entry)
            .find(|entry| entry.name == name)
    }

    /// MCP servers expose tools as `mcp__<server>__<tool>`; a prefix match on
    /// the server part is an exact-family match for the fast path.
    fn mcp_prefix_matches(entry: &IndexEntry, raw: &str) -> bool {
        let raw = raw.trim();
        entry.name.starts_with("mcp__") && raw.starts_with("mcp__") && entry.name.starts_with(raw)
    }

    /// Score every entry, apply the floor/threshold and sort by score desc, name asc.
    pub fn search(&self, raw: &str, min_score: f32, max_results: usize) -> Vec<Hit> {
        match Query::parse(raw) {
            Query::Select(name) => self.select_hit(&name, min_score, max_results),
            // Explicit discovery is a direct request: skip the minimum score.
            Query::Discover(name) => self.select_hit(&name, 0.0, max_results),
            Query::Keywords { terms, required } => {
                self.search_keywords(raw, &terms, &required, min_score, max_results)
            }
        }
    }

    fn select_hit(&self, name: &str, min_score: f32, max_results: usize) -> Vec<Hit> {
        let _ = min_score;
        self.find(name)
            .map(|entry| Hit {
                name: entry.name.clone(),
                score: 1.0,
            })
            .into_iter()
            .take(max_results)
            .collect()
    }

    fn entry_contains(&self, entry: &IndexEntry, word: &str) -> bool {
        let word = word.to_lowercase();
        entry.name.to_lowercase().contains(&word)
            || entry
                .search_hint
                .as_deref()
                .is_some_and(|hint| hint.to_lowercase().contains(&word))
            || entry.description.to_lowercase().contains(&word)
            || entry.schema_text.to_lowercase().contains(&word)
    }

    fn search_keywords(
        &self,
        raw: &str,
        terms: &[String],
        required: &[String],
        min_score: f32,
        max_results: usize,
    ) -> Vec<Hit> {
        let raw = raw.trim();
        let query = query_vector(&terms.join(" "));
        let query_has_cjk = terms.iter().any(|term| is_cjk_token(term));
        let mut hits: Vec<Hit> = self
            .entries
            .iter()
            .filter(|(entry, _)| required.iter().all(|word| self.entry_contains(entry, word)))
            .map(|(entry, vector)| {
                let mut score = cosine(&query, vector);
                if entry.name.eq_ignore_ascii_case(raw) || Self::mcp_prefix_matches(entry, raw) {
                    score = score.max(EXACT_MATCH_FLOOR);
                }
                (entry, score)
            })
            .filter(|(entry, score)| {
                if query_has_cjk && *score > 0.0 {
                    // A CJK query must actually match a CJK token; a score made
                    // only of ASCII coincidences is noise and is zeroed out.
                    let ascii_only = terms.iter().all(|term| !is_cjk_token(term));
                    let cjk_hit = terms.iter().any(|term| {
                        is_cjk_token(term)
                            && (entry.name.contains(term)
                                || entry
                                    .search_hint
                                    .as_deref()
                                    .is_some_and(|hint| hint.contains(term))
                                || entry.description.contains(term)
                                || entry.schema_text.contains(term))
                    });
                    ascii_only || cjk_hit
                } else {
                    true
                }
            })
            .map(|(entry, score)| Hit {
                name: entry.name.clone(),
                score,
            })
            .filter(|hit| hit.score >= min_score)
            .collect();
        hits.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.name.cmp(&right.name))
        });
        hits.truncate(max_results);
        hits
    }
}

#[cfg(test)]
#[path = "../tests/unit/index/tests.rs"]
mod tests;
