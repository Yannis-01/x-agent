//! Five-phase consolidation prompt and secret redaction.

use std::sync::LazyLock;

use context_management_contracts::memory::REFINE_INSTRUCTIONS;
use regex::Regex;

static ASSIGNMENT_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(api[_-]?key|token|secret|password)\s*([:=])\s*([^\s,;]+)").ok()
});
static SK_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\bsk-[A-Za-z0-9_-]+").ok());
static BEARER_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._-]+").ok());
static URL_QUERY_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)(https?://[^\s?]+)\?[^\s]*").ok());

/// Redact secrets and URL query segments from error text.
pub fn redact_secrets(input: &str) -> String {
    let mut output = input.to_owned();
    if let Some(regex) = ASSIGNMENT_RE.as_ref() {
        output = regex
            .replace_all(&output, "${1}${2}[REDACTED]")
            .into_owned();
    }
    if let Some(regex) = SK_RE.as_ref() {
        output = regex.replace_all(&output, "[REDACTED]").into_owned();
    }
    if let Some(regex) = BEARER_RE.as_ref() {
        output = regex.replace_all(&output, "Bearer [REDACTED]").into_owned();
    }
    if let Some(regex) = URL_QUERY_RE.as_ref() {
        output = regex.replace_all(&output, "$1").into_owned();
    }
    output
}

/// Redact secrets from a dream error.
pub fn redact_error(error: &str) -> String {
    redact_secrets(error)
}

/// Build the five-phase consolidation prompt with compile-time REFINE_INSTRUCTIONS.
pub fn build_consolidation_prompt(memory_dir: &str, context: Option<&str>) -> String {
    let mut prompt = format!(
        "You are consolidating the persistent memory directory at {memory_dir}.\n\
Follow the five phases in order. Never hard-delete memory files; archive obsolete or merged entries under `.archived/<category>/`.\n\n\
## Phase 1: Orient\nBrowse the existing memory files and MEMORY.md to understand what is already stored and what topics exist.\n\n\
## Phase 2: Gather\nReview daily logs, drifted memories and transcript signals. When searching transcripts use narrow retrieval (grep + tail -50); never read the entire JSONL transcript.\n\n\
## Phase 3: Consolidate\nMerge new or drifted content into existing topic files to avoid near-duplicates. Convert relative dates to absolute dates. Remove facts contradicted by newer evidence. Preserve existing frontmatter type/layer fields.\n\n\
## Phase 4: Prune\nKeep MEMORY.md at <= 200 lines and <= 25000 bytes (25KB). Each index line should be about 150 characters; move entries longer than ~200 characters into topic files.\n\n\
## Phase 5: Experience Refinement\nRead _experienceIndex.json to select a refinement subset; if there are no experience files skip this phase. After refinement rebuild the experience index.\n{REFINE_INSTRUCTIONS}\n\
Additional constraints: SKILL content is immutable; do not extract or rewrite it. Anti-fabrication: only reorganize, abstract or trim existing facts. Archive merged/obsolete entries under .archived/<category>/ instead of deleting them.\n"
    );
    if let Some(context) = context.filter(|value| !value.trim().is_empty()) {
        prompt.push_str("\n## Additional context\n");
        prompt.push_str(context.trim());
        prompt.push('\n');
    }
    prompt
}

/// Format Unix milliseconds as UTC `YYYY-MM-DD`.
pub fn format_date_utc(now_ms: i64) -> String {
    let day_ms = 86_400_000_i64;
    let days = now_ms.div_euclid(day_ms);
    let z = days + 719_468_i64;
    let era = z.div_euclid(146_097_i64);
    let doe = z - era * 146_097_i64;
    let yoe = (doe - doe / 1_460_i64 + doe / 36_524_i64 - doe / 146_096_i64) / 365_i64;
    let doy = doe - (365_i64 * yoe + yoe / 4_i64 - yoe / 100_i64);
    let mp = (5_i64 * doy + 2_i64) / 153_i64;
    let day = doy - (153_i64 * mp + 2_i64) / 5_i64 + 1_i64;
    let month = if mp < 10_i64 { mp + 3_i64 } else { mp - 9_i64 };
    let year = yoe + era * 400_i64 + i64::from(month <= 2_i64);
    format!("{year:04}-{month:02}-{day:02}")
}
