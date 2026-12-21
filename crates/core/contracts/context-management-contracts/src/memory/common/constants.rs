//! Shared memory domain constants and compile-time material.

use crate::memory::memory_auto_workspace::types::GateConfigParams;

/// Default gate configuration value.
pub const DEFAULT_GATE_CONFIG: GateConfigParams = GateConfigParams {
    adaptive_gate_enabled: true,
    ordinary_turn_extraction_enabled: true,
    compact_hard_attempt_enabled: true,
    cooldown_ms: DEFAULT_COOLDOWN_MS,
    context_pressure_ratio: DEFAULT_CONTEXT_PRESSURE_RATIO,
    tool_calls_between_extractions: DEFAULT_TOOL_CALLS_BETWEEN_EXTRACTIONS,
    compact_barrier_timeout_ms: 0_i64,
    normal_delta_ratio: DEFAULT_NORMAL_DELTA_RATIO,
    high_delta_ratio: DEFAULT_HIGH_DELTA_RATIO,
    normal_delta_tokens_cap: DEFAULT_NORMAL_DELTA_TOKENS_CAP,
    high_delta_tokens_cap: DEFAULT_HIGH_DELTA_TOKENS_CAP,
    normal_delta_tokens: DEFAULT_NORMAL_DELTA_TOKENS_CAP,
    high_delta_tokens: DEFAULT_HIGH_DELTA_TOKENS_CAP,
    memory_extract_interval: DEFAULT_MEMORY_EXTRACT_INTERVAL,
};

/// Dream Phase 5 refine instructions shared with `memory-experience` by contract.
pub const REFINE_INSTRUCTIONS: &str = "\
You are refining the experience memory library. Follow these 7 steps systematically:
Step 0: Scope selection (driven by the consolidation gate).
Step 1: Completeness check of frontmatter fields.
Step 2: Systematic evaluation of quality_score (6 dimensions) and utility_score (4 dimensions).
Step 3: Similarity judgement using SIMILARITY_WEIGHTS (scenario 0.3, problemPatterns 0.25, keywords 0.20, solution 0.15, category 0.10); >= 0.75 merge, 0.45-0.75 cross-reference, < 0.45 independent.
Step 4: Action decision: keep, update, downgrade, merge, or archive.
Step 5: Update and generalize without fabricating anything.
Step 6: Merge near duplicates into the higher utility primary.
Step 7: Archive merged/obsolete entries under .archived/<category>/ without hard deletion.
Tier mapping (by utility_score): S=85-100, A=70-84, B=50-69, C=30-49, D=0-29.
LOW_QUALITY_PENALTY: 0=0, 1=-8, 2=-15, >=3=-22 plus hard filtering from default retrieval.
Anti-fabrication: only reorganize/abstract/trim existing content; never invent new root causes, steps or boundary conditions; keep unverified fields unchanged or mark as pending verification; never generalize a one-off into always.
SKILL invariant: do not extract or rewrite SKILL file content into experience files; keep existing SKILL-derived content unchanged.
";

/// Default eviction max age in days (Tier 1).
pub const DEFAULT_MAX_AGE_DAYS: i32 = 15_i32;

/// Default eviction minimum recall count (Tier 1).
pub const DEFAULT_MIN_RECALL_COUNT: i32 = 3_i32;

/// Default eviction protection window in days.
pub const DEFAULT_PROTECTION_DAYS: i32 = 3_i32;

/// Default auto eviction file threshold.
pub const DEFAULT_MAX_FILES: i32 = 150_i32;

/// Default compact token threshold fallback.
pub const DEFAULT_AUTO_COMPACT_THRESHOLD: i64 = 150_000_i64;

/// Default memory extract interval for fixed-round mode.
pub const DEFAULT_MEMORY_EXTRACT_INTERVAL: i32 = 15_i32;

/// Default consecutive failure threshold for extraction breaker.
pub const DEFAULT_MAX_CONSECUTIVE_FAILURES: u32 = 3_u32;

/// Default extraction breaker cooldown in milliseconds (10 minutes).
pub const DEFAULT_COOLDOWN_MS: i64 = 600_000_i64;

/// Default normal delta ratio.
pub const DEFAULT_NORMAL_DELTA_RATIO: f64 = 0.10_f64;

/// Default high delta ratio.
pub const DEFAULT_HIGH_DELTA_RATIO: f64 = 0.20_f64;

/// Default normal delta token cap.
pub const DEFAULT_NORMAL_DELTA_TOKENS_CAP: i64 = 20_000_i64;

/// Default high delta token cap.
pub const DEFAULT_HIGH_DELTA_TOKENS_CAP: i64 = 40_000_i64;

/// Default context pressure ratio.
pub const DEFAULT_CONTEXT_PRESSURE_RATIO: f64 = 0.65_f64;

/// Default tool calls between extractions.
pub const DEFAULT_TOOL_CALLS_BETWEEN_EXTRACTIONS: i32 = 8_i32;

/// Default memory fork idle timeout in milliseconds (120 seconds).
pub const DEFAULT_FORK_IDLE_TIMEOUT_MS: i64 = 120_000_i64;

/// Default pending drain timeout in milliseconds (60 seconds).
pub const DEFAULT_DRAIN_TIMEOUT_MS: u64 = 60_000_u64;

/// Default memory extract status timeout in milliseconds.
pub const MEMORY_SCAN_TIMEOUT_MS: u32 = 2_000_u32;

/// Default session closed drain timeout in milliseconds.
pub const SESSION_CLOSED_DRAIN_TIMEOUT_MS: u64 = 60_000_u64;

/// Default trailing runs cap for experience extraction.
pub const MAX_TRAILING_RUNS: u32 = 2_u32;

/// Default experiences per session cap.
pub const MAX_EXPERIENCES_PER_SESSION: u32 = 1_u32;

/// Default dream min hours between consolidations.
pub const DEFAULT_DREAM_MIN_HOURS: u32 = 24_u32;

/// Default dream min touched sessions.
pub const DEFAULT_DREAM_MIN_SESSIONS: u32 = 5_u32;

/// Default dream lock stale threshold (1 hour).
pub const HOLDER_STALE_MS: i64 = 3_600_000_i64;

/// Default dream task progress turn window.
pub const DREAM_TASK_MAX_TURNS: usize = 30_usize;

/// Default dream timeout in milliseconds (5 minutes).
pub const DREAM_TIMEOUT_MS: u64 = 300_000_u64;

/// Default session memory section character limit.
pub const SESSION_MEMORY_MAX_SECTION_CHARS: usize = 8_000_usize;

/// Default session memory max section tokens.
pub const SESSION_MEMORY_MAX_SECTION_TOKENS: u32 = 2_000_u32;

/// Default session memory max total tokens.
pub const SESSION_MEMORY_MAX_TOTAL_TOKENS: u32 = 12_000_u32;

/// Session memory update growth token threshold.
pub const SESSION_MEMORY_UPDATE_TOKENS: u32 = 5_000_u32;

/// Session memory init token threshold.
pub const SESSION_MEMORY_INIT_TOKENS: u32 = 10_000_u32;

/// Tool calls threshold between session memory updates.
pub const SESSION_MEMORY_TOOL_CALLS: u32 = 3_u32;

/// Extract subagent allowlist (projection whitelist, not blacklist).
pub const EXTRACTOR_ALLOWED_TOOL_NAMES: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Bash",
    "Edit",
    "Write",
    "ToolSearch",
];

/// Fixed chapter headings of the session memory template.
pub const SESSION_MEMORY_CHAPTERS: &[&str] = &[
    "Session Title",
    "Current State",
    "Task specification",
    "Files and Functions",
    "Workflow",
    "Errors & Corrections",
    "Codebase and System Documentation",
    "Learnings",
    "Key results",
    "Worklog",
];

/// Durable signal semantic classes (9 classes covered by 10 regex patterns).
pub const DURABLE_SIGNAL_CLASS_COUNT: usize = 9_usize;

/// Durable signal pattern count.
pub const DURABLE_SIGNAL_PATTERN_COUNT: usize = 10_usize;
