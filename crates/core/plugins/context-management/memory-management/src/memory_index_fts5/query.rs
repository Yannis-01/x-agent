//! Query-side filtering and ranking for FTS5 matches.

use std::collections::{HashMap, HashSet};

use context_management_contracts::memory::{Fts5Match, MemoryError};
use rusqlite::Connection;

use crate::memory_index_fts5::{scan::mtime_ms, schema::sql_error, tokenize::token_weight};

/// One selected query term after P0 filtering.
#[derive(Debug, Clone)]
pub(crate) struct QueryTerm {
    pub term: String,
    pub weight: f64,
}

struct RawRow {
    filename: String,
    filepath: String,
    description: String,
    kind: String,
    layer: Option<String>,
    description_tokens: String,
    content_tokens: String,
    bm25: f64,
}

fn quote_term(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn load_vocab(connection: &Connection) -> Result<HashMap<String, i64>, MemoryError> {
    let mut statement = connection
        .prepare("SELECT term, doc FROM memory_vocab")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(sql_error)?;
    let mut vocab = HashMap::new();
    for row in rows {
        let (term, doc) = row.map_err(sql_error)?;
        vocab.insert(term, doc);
    }
    Ok(vocab)
}

/// Apply P1 question-word removal, stop-word filtering and P0 dynamic IDF.
pub(crate) fn select_query_terms(
    connection: &Connection,
    query: &str,
    total_docs: i64,
) -> Result<Vec<QueryTerm>, MemoryError> {
    let tokens = crate::memory_index_fts5::tokenize::tokenize_fts5_query(query);
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let vocab = if total_docs >= 10_i64 {
        load_vocab(connection)?
    } else {
        HashMap::new()
    };
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for token in tokens {
        if !seen.insert(token.clone()) {
            continue;
        }
        if total_docs >= 10_i64
            && let Some(doc) = vocab.get(&token)
            && (*doc as f64 / total_docs as f64) > 0.3_f64
        {
            continue;
        }
        let weight = token_weight(&token);
        selected.push(QueryTerm {
            term: token,
            weight,
        });
    }
    Ok(selected)
}

fn excluded(terms: &HashSet<String>, kind: &str, layer: Option<&str>) -> bool {
    let lower_kind = kind.to_ascii_lowercase();
    let lower_layer = layer.unwrap_or_default().to_ascii_lowercase();
    if terms.contains(&lower_kind) {
        return true;
    }
    if terms.contains("persistent") {
        if lower_layer == "persistent" {
            return true;
        }
        if lower_layer.is_empty() && matches!(lower_kind.as_str(), "user" | "feedback") {
            return true;
        }
    }
    false
}

fn token_set(row: &RawRow) -> HashSet<&str> {
    row.description_tokens
        .split_whitespace()
        .chain(row.content_tokens.split_whitespace())
        .collect()
}

fn fetch_rows(connection: &Connection, terms: &[QueryTerm]) -> Result<Vec<RawRow>, MemoryError> {
    let match_expr = terms
        .iter()
        .map(|term| quote_term(&term.term))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut statement = connection
        .prepare(
            "SELECT filename, filepath, original_description, type, layer,
                    description, content, -bm25(memory_index) AS score
             FROM memory_index
             WHERE memory_index MATCH ?1",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([match_expr], |row| {
            Ok(RawRow {
                filename: row.get(0)?,
                filepath: row.get(1)?,
                description: row.get(2)?,
                kind: row.get(3)?,
                layer: row.get(4)?,
                description_tokens: row.get(5)?,
                content_tokens: row.get(6)?,
                bm25: row.get(7)?,
            })
        })
        .map_err(sql_error)?;
    let mut result = Vec::new();
    for row in rows {
        result.push(row.map_err(sql_error)?);
    }
    Ok(result)
}

/// Run the three-layer filtered query and return at most five matches.
pub(crate) fn run_query(
    connection: &Connection,
    query: &str,
    already_surfaced: &HashSet<String>,
    exclude_types: &HashSet<String>,
) -> Result<Vec<Fts5Match>, MemoryError> {
    let total_docs: i64 = connection
        .query_row("SELECT COUNT(*) FROM memory_index", [], |row| row.get(0))
        .map_err(sql_error)?;
    if total_docs == 0_i64 {
        return Ok(Vec::new());
    }
    let terms = select_query_terms(connection, query, total_docs)?;
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let excluded_terms: HashSet<String> = exclude_types
        .iter()
        .map(|value| value.to_ascii_lowercase())
        .collect();
    let rows = fetch_rows(connection, &terms)?;
    let mut ranked = Vec::new();
    for row in rows {
        if excluded(&excluded_terms, &row.kind, row.layer.as_deref()) {
            continue;
        }
        if already_surfaced.contains(&row.filepath) || already_surfaced.contains(&row.filename) {
            continue;
        }
        let set = token_set(&row);
        let hit_weight: f64 = terms
            .iter()
            .filter(|term| set.contains(term.term.as_str()))
            .map(|term| term.weight)
            .sum();
        if hit_weight < 2.0_f64 {
            continue;
        }
        let score = row.bm25.max(0.0_f64) + hit_weight;
        ranked.push((row, score));
    }
    ranked.sort_by(|(left, left_score), (right, right_score)| {
        right_score
            .total_cmp(left_score)
            .then_with(|| left.filepath.cmp(&right.filepath))
    });
    let Some((_, top_score)) = ranked.first() else {
        return Ok(Vec::new());
    };
    let top_score = *top_score;
    let mut matches = Vec::new();
    for (row, score) in ranked {
        let normalized = if top_score > 0.0_f64 {
            score / top_score
        } else {
            0.0_f64
        };
        if normalized < 0.1_f64 {
            continue;
        }
        matches.push(Fts5Match {
            filename: row.filename,
            filepath: row.filepath,
            description: row.description,
            r#type: row.kind,
            score,
            normalized_score: normalized,
        });
        if matches.len() >= 5_usize {
            break;
        }
    }
    Ok(matches)
}

pub(crate) fn file_mtime_ms(path: &str) -> i64 {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map(mtime_ms)
        .unwrap_or(0_i64)
}
