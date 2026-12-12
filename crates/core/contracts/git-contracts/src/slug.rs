use crate::model::GitError;
use std::path::{Component, Path, PathBuf};

/// Maximum length in bytes of a caller-supplied slug (leaving headroom for `_r2` / `wf_`).
pub const MAX_SLUG_INPUT_LEN: usize = 61;
/// Maximum length in bytes of a materialized worktree slug (including `wf_` or `_r2`).
pub const MAX_SLUG_LEN: usize = 64;
/// Single workflow prefix constant; never double-applied.
pub const WF_SLUG_PREFIX: &str = "wf_";
/// Single agent temporary worktree prefix (`agent-a<7hex>`).
pub const AGENT_SLUG_PREFIX: &str = "agent-a";

fn validate_slug_with_limit(slug: &str, max_len: usize) -> Result<(), GitError> {
    if slug.is_empty() {
        return Err(GitError::InvalidSlug("slug must not be empty".to_owned()));
    }
    if slug.len() > max_len {
        return Err(GitError::InvalidSlug(format!(
            "slug exceeds maximum length of {max_len} bytes"
        )));
    }
    if slug.starts_with('/') || slug.ends_with('/') || slug.contains("//") {
        return Err(GitError::InvalidSlug(
            "slug must not have leading, trailing, or consecutive '/'".to_owned(),
        ));
    }
    for segment in slug.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(GitError::InvalidSlug(
                "slug must not contain empty, '.' or '..' path segments".to_owned(),
            ));
        }
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
    {
        return Err(GitError::InvalidSlug(
            "slug may only contain ASCII alphanumeric, '.', '_', '-', or '/' characters".to_owned(),
        ));
    }
    Ok(())
}

/// Validates a user/caller-supplied slug before any prefix or conflict suffix is attached.
pub fn validate_input_slug(slug: &str) -> Result<(), GitError> {
    validate_slug_with_limit(slug, MAX_SLUG_INPUT_LEN)
}

/// Validates a materialized slug (`<= 64` bytes, e.g. with `wf_` prefix or `_r2` suffix).
pub fn validate_product_slug(slug: &str) -> Result<(), GitError> {
    validate_slug_with_limit(slug, MAX_SLUG_LEN)
}

/// Applies `WF_SLUG_PREFIX` idempotently, preventing the historical double `wf_wf_` prefix bug.
pub fn normalize_workflow_slug(slug: &str) -> Result<String, GitError> {
    let trimmed = slug.strip_prefix(WF_SLUG_PREFIX).unwrap_or(slug);
    validate_input_slug(trimmed)?;
    let normalized = format!("{WF_SLUG_PREFIX}{trimmed}");
    validate_product_slug(&normalized)?;
    Ok(normalized)
}

/// Builds a whitelisted temporary worktree slug (`agent-a<7hex>`) from an agent or UUID seed.
pub fn build_agent_worktree_slug(seed: &str) -> String {
    let mut hex: String = seed
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .take(7)
        .collect();
    if hex.len() < 7 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in seed.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        let hashed = format!("{h:07x}");
        for c in hashed.chars() {
            if hex.len() >= 7 {
                break;
            }
            hex.push(c);
        }
    }
    format!("{AGENT_SLUG_PREFIX}{hex}")
}

/// Builds a whitelisted workflow worktree slug (`wf_<runId>-<key>`), preventing double `wf_wf_`
/// prefixes and normalizing invalid characters in `<key>` / `<runId>` within `MAX_SLUG_INPUT_LEN`.
pub fn build_workflow_worktree_slug(run_id: &str, step_key: &str) -> Result<String, GitError> {
    let raw_run = run_id.strip_prefix(WF_SLUG_PREFIX).unwrap_or(run_id);
    let clean_run = sanitize_slug_part(raw_run);
    let clean_key = sanitize_slug_part(step_key);
    if clean_run.is_empty() || clean_key.is_empty() {
        return Err(GitError::InvalidSlug(
            "workflow run_id and step_key must not be empty".to_owned(),
        ));
    }
    let mut combined = format!("{WF_SLUG_PREFIX}{clean_run}-{clean_key}");
    if combined.len() > MAX_SLUG_INPUT_LEN {
        combined.truncate(MAX_SLUG_INPUT_LEN);
        while combined.ends_with('/') {
            combined.pop();
        }
    }
    validate_product_slug(&combined)?;
    Ok(combined)
}

fn sanitize_slug_part(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

/// Checks whether a directory basename matches the exact 5-pattern auto-cleanup whitelist
/// (`F-GIT-03`): `agent-a<7hex>`, `wf_<runId>-<key>`, `wf-<idx>`, `bridge-<id>`, or
/// `job-<template>-<8hex>` (with optional `_r<digits>` retry suffix). User-created worktrees
/// such as `agent-my-feature` or `wf-myfeature` intentionally return `false`.
pub fn is_whitelisted_cleanup_slug(slug: &str) -> bool {
    if validate_product_slug(slug).is_err() {
        return false;
    }
    let base = match slug.rsplit_once("_r") {
        Some((head, digits))
            if !head.is_empty()
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            head
        }
        _ => slug,
    };
    if base.contains('/') {
        return false;
    }
    if let Some(hex) = base.strip_prefix(AGENT_SLUG_PREFIX) {
        return hex.len() == 7 && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if let Some(rest) = base.strip_prefix(WF_SLUG_PREFIX) {
        return rest
            .split_once('-')
            .is_some_and(|(run_id, key)| !run_id.is_empty() && !key.is_empty());
    }
    if let Some(digits) = base.strip_prefix("wf-") {
        return !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    }
    if let Some(id) = base.strip_prefix("bridge-") {
        return !id.is_empty();
    }
    if let Some(rest) = base.strip_prefix("job-") {
        return rest.rsplit_once('-').is_some_and(|(template, hex)| {
            !template.is_empty() && hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit())
        });
    }
    false
}

/// Builds a retry slug such as `<slug>_r2` within `MAX_SLUG_LEN`.
pub fn retry_slug(slug: &str, attempt: u32) -> Result<String, GitError> {
    validate_product_slug(slug)?;
    let suffix = format!("_r{attempt}");
    let max_base = MAX_SLUG_LEN.saturating_sub(suffix.len());
    let candidate = if slug.len() <= max_base {
        format!("{slug}{suffix}")
    } else {
        format!("{}{suffix}", &slug[..max_base])
    };
    validate_product_slug(&candidate)?;
    Ok(candidate)
}

/// Derives the branch name used for a worktree slug.
pub fn branch_name_for_slug(slug: &str) -> String {
    format!("worktree-{slug}")
}

/// Computes the standard `<repo_root>/.codeagent/worktrees/<slug>` path.
pub fn worktree_path_for(repo_root: &Path, slug: &str) -> Result<PathBuf, GitError> {
    validate_product_slug(slug)?;
    let mut path = repo_root.join(".codeagent").join("worktrees");
    for segment in slug.split('/') {
        path.push(segment);
    }
    Ok(path)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Checks the 5-pattern cleanup whitelist structurally against `repo_root`.
pub fn is_whitelisted_worktree_path(repo_root: &Path, candidate: &Path) -> bool {
    let base = normalize_lexical(repo_root);
    let target = normalize_lexical(candidate);
    let Ok(rel) = target.strip_prefix(&base) else {
        return false;
    };
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str().map(str::to_owned),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return false;
    }
    match parts.as_slice() {
        [first, second, rest @ ..]
            if first == ".codeagent" && second == "worktrees" && !rest.is_empty() =>
        {
            true
        }
        [first, rest @ ..] if first == "worktrees" && !rest.is_empty() => true,
        [first, rest @ ..] if first == ".worktrees" && !rest.is_empty() => true,
        [first, second, rest @ ..]
            if first == ".git" && second == "worktrees" && !rest.is_empty() =>
        {
            true
        }
        [first, rest @ ..]
            if first == ".cac"
                && rest.first().is_some_and(|s| s == "worktrees")
                && rest.len() > 1 =>
        {
            true
        }
        _ => false,
    }
}
