//! Two-stage experience retrieval scoring, reranking and injection rendering.

use std::{fs, path::Path};

use context_management_contracts::memory::{
    ExperienceDocument, ExperienceIndexEntry, LexicalIndex, RankedExperience, RelevantSection,
    RetrievalResult,
};

use crate::memory_experience::{
    constants::{
        BM25F_B, BM25F_K1, BOOSTING, FIELD_WEIGHTS, INJECT_TOKEN_BUDGET, MAX_PARALLEL_CANDIDATES,
        MIN_DECAY_RATIO, MIN_FINAL_SCORE, MIN_STAGE1_SCORE, SCORING_WEIGHTS, SECTION_WEIGHTS,
        STRONG_MATCH_THRESHOLD, low_quality_penalty,
    },
    index::entry_fields,
    preprocess::{PreprocessedQuery, tokenize_field},
};

/// Parse Markdown sections from body content.
pub fn parse_sections(content: &str) -> Vec<RelevantSection> {
    let body = crate::memory_experience::frontmatter::strip_frontmatter(content);
    let mut sections: Vec<RelevantSection> = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut current_content = String::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            if let Some(heading_name) = current_heading.take() {
                sections.push(RelevantSection {
                    heading: heading_name,
                    content: current_content.trim().to_owned(),
                });
            }
            current_heading = Some(heading.trim().to_owned());
            current_content.clear();
        } else if current_heading.is_some() {
            current_content.push_str(line);
            current_content.push('\n');
        }
    }
    if let Some(heading) = current_heading {
        sections.push(RelevantSection {
            heading,
            content: current_content.trim().to_owned(),
        });
    }
    sections
}

/// Guidance summary line (first line of 做法/下次更快 section, else first body line).
pub fn guidance_summary(content: &str) -> String {
    let sections = parse_sections(content);
    for preferred in ["做法", "下次更快"] {
        if let Some(section) = sections.iter().find(|section| section.heading == preferred)
            && let Some(line) = section
                .content
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
        {
            return line.to_owned();
        }
    }
    crate::memory_experience::frontmatter::strip_frontmatter(content)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn query_terms(query: &PreprocessedQuery, token: &str, allow_synonyms: bool) -> Vec<String> {
    let mut terms = vec![token.to_owned()];
    if allow_synonyms
        && !query.strong_tokens.contains(&token.to_owned())
        && let Some(synonyms) = query.synonyms.get(token)
    {
        terms.extend(synonyms.iter().cloned());
    }
    terms
}

fn text_hits(text: &str, terms: &[String]) -> bool {
    let lower = text.to_ascii_lowercase();
    terms
        .iter()
        .any(|term| lower.contains(&term.to_ascii_lowercase()))
}

fn section_bonus(sections: &[RelevantSection], query: &PreprocessedQuery) -> f64 {
    let mut bonus = 0.0_f64;
    for (heading, weight) in SECTION_WEIGHTS {
        if let Some(section) = sections.iter().find(|section| section.heading == *heading) {
            let matched = query.filtered_tokens.iter().any(|token| {
                let terms = query_terms(query, token, true);
                text_hits(&section.content, &terms) || text_hits(&section.heading, &terms)
            });
            if matched {
                bonus += *weight;
            }
        }
    }
    bonus
}

fn v1_stage1_score(entry: &ExperienceIndexEntry, query: &PreprocessedQuery) -> f64 {
    let patterns = entry.problem_patterns.join(" ");
    let keywords = entry.keywords.join(" ");
    let category = entry.category.as_str();
    let mut base = 0.0_f64;
    for token in &query.filtered_tokens {
        if text_hits(&patterns, std::slice::from_ref(token)) {
            base += SCORING_WEIGHTS.problem_patterns;
        }
        if text_hits(&keywords, std::slice::from_ref(token)) {
            base += SCORING_WEIGHTS.keywords;
        }
        if text_hits(category, std::slice::from_ref(token)) {
            base += SCORING_WEIGHTS.category;
        }
        if text_hits(&entry.title, std::slice::from_ref(token)) {
            base += SCORING_WEIGHTS.title;
        }
        if text_hits(&entry.filename, std::slice::from_ref(token)) {
            base += SCORING_WEIGHTS.path;
        }
    }
    if base <= 0.0_f64 {
        return 0.0_f64;
    }
    let effective_quality =
        (entry.quality_score + low_quality_penalty(entry.low_quality_recall_count)).max(0.0_f64);
    let boost = BOOSTING.for_tier(entry.tier)
        * (1.0_f64 + effective_quality * BOOSTING.quality_score_factor);
    base * boost
}

struct Bm25fOutcome {
    raw_score: f64,
    distinct_hits: usize,
    has_strong_hit: bool,
}

fn bm25f_score(
    entry: &ExperienceIndexEntry,
    query: &PreprocessedQuery,
    lexical: &LexicalIndex,
) -> Bm25fOutcome {
    let fields = entry_fields(entry);
    let tokenized: Vec<(&str, Vec<String>, f64)> = fields
        .iter()
        .map(|(name, text)| {
            let weight = match *name {
                "title" => FIELD_WEIGHTS.title,
                "problem_patterns" => FIELD_WEIGHTS.problem_patterns,
                "keywords" => FIELD_WEIGHTS.keywords,
                "path" => FIELD_WEIGHTS.path,
                _ => FIELD_WEIGHTS.category,
            };
            (*name, tokenize_field(text), weight)
        })
        .collect();
    let total_entries = lexical.total_entries.max(1_u32) as f64;
    let mut raw_score = 0.0_f64;
    let mut distinct_hits = 0_usize;
    let mut has_strong_hit = false;
    for token in &query.filtered_tokens {
        let strong = query.strong_tokens.contains(token);
        let mut token_hit = false;
        let df = lexical.df.get(token).copied().unwrap_or(0_u32).max(1_u32) as f64;
        let idf = (1.0_f64 + (total_entries - df + 0.5_f64) / (df + 0.5_f64)).ln();
        let mut weighted_tf = 0.0_f64;
        for (index, (name, tokens, weight)) in tokenized.iter().enumerate() {
            let allow_synonyms = matches!(*name, "problem_patterns" | "keywords");
            let terms = query_terms(query, token, allow_synonyms);
            let tf = tokens
                .iter()
                .filter(|field_token| terms.iter().any(|term| term == *field_token))
                .count() as f64;
            if tf <= 0.0_f64 {
                continue;
            }
            token_hit = true;
            if strong {
                has_strong_hit = true;
            }
            let avg_dl = lexical
                .avg_field_length
                .get(*name)
                .copied()
                .filter(|value| *value > 0.0_f64)
                .unwrap_or_else(|| {
                    let total: f64 = tokenized
                        .iter()
                        .map(|(_, field_tokens, _)| field_tokens.len() as f64)
                        .sum();
                    (total / tokenized.len().max(1_usize) as f64).max(1.0_f64)
                });
            let dl = tokens.len().max(1) as f64;
            let normalization = (1.0_f64 - BM25F_B) + BM25F_B * (dl / avg_dl);
            let mut field_contribution = tf * weight / normalization.max(0.0001_f64);
            if strong {
                field_contribution *= 2.0_f64;
            }
            let _ = index;
            weighted_tf += field_contribution;
        }
        if token_hit {
            distinct_hits += 1_usize;
            raw_score += idf * (weighted_tf * (BM25F_K1 + 1.0_f64)) / (weighted_tf + BM25F_K1);
        }
    }
    if has_strong_hit {
        raw_score *= 2.0_f64;
    }
    Bm25fOutcome {
        raw_score,
        distinct_hits,
        has_strong_hit,
    }
}

fn reflection_matches(entry: &ExperienceIndexEntry, signature: &str) -> bool {
    let lower = signature.to_ascii_lowercase();
    let fields = entry_fields(entry);
    fields
        .iter()
        .any(|(_, text)| text.to_ascii_lowercase().contains(&lower))
}

fn load_documents_parallel(
    memory_dir: &Path,
    candidates: Vec<(ExperienceIndexEntry, f64)>,
) -> Vec<(ExperienceIndexEntry, f64, ExperienceDocument)> {
    let handles: Vec<_> = candidates
        .into_iter()
        .take(MAX_PARALLEL_CANDIDATES)
        .map(|(entry, score)| {
            let path = memory_dir.join(&entry.filename);
            std::thread::spawn(move || {
                fs::read_to_string(path).ok().map(|content| {
                    let document = ExperienceDocument {
                        filename: entry.filename.clone(),
                        content,
                    };
                    (entry, score, document)
                })
            })
        })
        .collect();
    handles
        .into_iter()
        .filter_map(|handle| handle.join().ok().flatten())
        .collect()
}

fn ranked_from_document(
    _entry: ExperienceIndexEntry,
    document: ExperienceDocument,
    stage1_score: f64,
    query: &PreprocessedQuery,
    sections_enabled: bool,
) -> RankedExperience {
    let sections = parse_sections(&document.content);
    let score = stage1_score + section_bonus(&sections, query);
    let guidance = guidance_summary(&document.content);
    RankedExperience {
        experience: document,
        score,
        guidance_summary: guidance,
        sections: sections_enabled.then_some(sections),
    }
}

/// V1 retrieval: includes matching, top-1 document rerank.
pub fn retrieve_v1(
    memory_dir: &Path,
    entries: &[ExperienceIndexEntry],
    query: &PreprocessedQuery,
) -> RetrievalResult {
    let mut stage1: Vec<(ExperienceIndexEntry, f64)> = Vec::new();
    for entry in entries {
        if entry.low_quality_recall_count
            >= crate::memory_experience::constants::LOW_QUALITY_HIT_THRESHOLD
        {
            continue;
        }
        let score = v1_stage1_score(entry, query);
        if score >= MIN_STAGE1_SCORE {
            stage1.push((entry.clone(), score));
        }
    }
    if stage1.is_empty() {
        return RetrievalResult {
            experiences: Vec::new(),
            is_empty: true,
            exit_reason: context_management_contracts::memory::RetrieveExitReason::NoCandidates,
            stage1_candidates: 0_usize,
        };
    }
    stage1.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.filename.cmp(&right.0.filename))
    });
    let candidate_count = stage1.len();
    stage1.truncate(1_usize);
    let loaded = load_documents_parallel(memory_dir, stage1);
    let mut ranked: Vec<RankedExperience> = loaded
        .into_iter()
        .map(|(entry, score, document)| ranked_from_document(entry, document, score, query, false))
        .filter(|ranked| ranked.score >= MIN_FINAL_SCORE)
        .collect();
    ranked.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.experience.filename.cmp(&right.experience.filename))
    });
    if ranked.is_empty() {
        return RetrievalResult {
            experiences: Vec::new(),
            is_empty: true,
            exit_reason: context_management_contracts::memory::RetrieveExitReason::NoCandidates,
            stage1_candidates: candidate_count,
        };
    }
    ranked.truncate(1_usize);
    RetrievalResult {
        experiences: ranked,
        is_empty: false,
        exit_reason: context_management_contracts::memory::RetrieveExitReason::Success,
        stage1_candidates: candidate_count,
    }
}

/// V2 retrieval: BM25F, rejection threshold, strong signals, reflection, decay and top-3.
pub fn retrieve_v2(
    memory_dir: &Path,
    entries: &[ExperienceIndexEntry],
    lexical: &LexicalIndex,
    query: &PreprocessedQuery,
) -> RetrievalResult {
    let mut stage1: Vec<(ExperienceIndexEntry, f64)> = Vec::new();
    for entry in entries {
        if entry.low_quality_recall_count
            >= crate::memory_experience::constants::LOW_QUALITY_HIT_THRESHOLD
        {
            continue;
        }
        let outcome = bm25f_score(entry, query, lexical);
        if outcome.raw_score <= 0.0_f64 {
            continue;
        }
        if outcome.distinct_hits < 2
            && !outcome.has_strong_hit
            && outcome.raw_score < STRONG_MATCH_THRESHOLD
        {
            continue;
        }
        let effective_quality = (entry.quality_score
            + low_quality_penalty(entry.low_quality_recall_count))
        .max(0.0_f64);
        let mut score = outcome.raw_score
            * BOOSTING.for_tier(entry.tier)
            * (1.0_f64 + effective_quality * BOOSTING.quality_score_factor);
        if let Some(signature) = query.error_signature.as_deref()
            && reflection_matches(entry, signature)
        {
            score += 2.0_f64;
        }
        stage1.push((entry.clone(), score));
    }
    if stage1.is_empty() {
        return RetrievalResult {
            experiences: Vec::new(),
            is_empty: true,
            exit_reason: context_management_contracts::memory::RetrieveExitReason::NoCandidates,
            stage1_candidates: 0_usize,
        };
    }
    stage1.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.filename.cmp(&right.0.filename))
    });
    let candidate_count = stage1.len();
    stage1.truncate(MAX_PARALLEL_CANDIDATES);
    let loaded = load_documents_parallel(memory_dir, stage1);
    let mut ranked: Vec<RankedExperience> = loaded
        .into_iter()
        .map(|(entry, score, document)| ranked_from_document(entry, document, score, query, true))
        .collect();
    ranked.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.experience.filename.cmp(&right.experience.filename))
    });
    let Some(top) = ranked.first().map(|ranked| ranked.score) else {
        return RetrievalResult {
            experiences: Vec::new(),
            is_empty: true,
            exit_reason: context_management_contracts::memory::RetrieveExitReason::NoCandidates,
            stage1_candidates: candidate_count,
        };
    };
    ranked.retain(|ranked| ranked.score >= top * MIN_DECAY_RATIO);
    ranked.retain(|ranked| ranked.score >= MIN_FINAL_SCORE);
    ranked.truncate(3_usize);
    if ranked.is_empty() {
        return RetrievalResult {
            experiences: Vec::new(),
            is_empty: true,
            exit_reason: context_management_contracts::memory::RetrieveExitReason::NoCandidates,
            stage1_candidates: candidate_count,
        };
    }
    RetrievalResult {
        experiences: ranked,
        is_empty: false,
        exit_reason: context_management_contracts::memory::RetrieveExitReason::Success,
        stage1_candidates: candidate_count,
    }
}

/// Render retrieval result for attachment injection.
pub fn render_injection(result: &RetrievalResult, v2: bool) -> String {
    if result.experiences.is_empty() {
        return String::new();
    }
    let max_chars = INJECT_TOKEN_BUDGET.saturating_mul(4_usize);
    let mut output = String::from("[Relevant experience]\n");
    if !v2 {
        for ranked in &result.experiences {
            if !ranked.guidance_summary.is_empty() {
                output.push_str(&ranked.guidance_summary);
                output.push('\n');
            }
        }
    } else {
        let order = ["做法", "关键信号", "场景", "证据或例子", "证据"];
        for ranked in &result.experiences {
            let Some(sections) = ranked.sections.as_ref() else {
                if !ranked.guidance_summary.is_empty() {
                    output.push_str(&ranked.guidance_summary);
                    output.push('\n');
                }
                continue;
            };
            for heading in order {
                if let Some(section) = sections.iter().find(|section| section.heading == heading) {
                    output.push_str("## ");
                    output.push_str(&section.heading);
                    output.push('\n');
                    output.push_str(&section.content);
                    output.push('\n');
                }
            }
        }
    }
    if output.chars().count() > max_chars {
        let truncated: String = output.chars().take(max_chars).collect();
        return truncated;
    }
    output
}
