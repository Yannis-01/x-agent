//! Experience memory constants and refine prompt material.

use context_management_contracts::memory::{ExperienceIndex, MemoryError, TierLevel};

/// V1 total retrieval timeout in milliseconds.
pub const RETRIEVAL_TIMEOUT_MS: u64 = 300_u64;
/// V2 total retrieval timeout in milliseconds.
pub const RETRIEVAL_V2_TIMEOUT_MS: u64 = 2000_u64;
/// Final minimum score (V1 and V2).
pub const MIN_FINAL_SCORE: f64 = 6.0_f64;
/// V2 decay floor ratio against top-1.
pub const MIN_DECAY_RATIO: f64 = 0.5_f64;
/// V1 stage-1 minimum score.
pub const MIN_STAGE1_SCORE: f64 = 3.5_f64;
/// V2 stage-1 budget (diagnostics only).
pub const STAGE1_BUDGET_MS: u64 = 150_u64;
/// V2 stage-2 budget (diagnostics only).
pub const STAGE2_BUDGET_MS: u64 = 150_u64;
/// V2 injection token budget.
pub const INJECT_TOKEN_BUDGET: usize = 2000_usize;
/// Injection budget in milliseconds.
pub const INJECT_BUDGET_MS: u64 = 50_u64;
/// V2 rejection threshold (BM25F score branch).
pub const STRONG_MATCH_THRESHOLD: f64 = 5.0_f64;
/// Low-quality hard filter threshold.
pub const LOW_QUALITY_HIT_THRESHOLD: u32 = 3_u32;
/// V2 stage-2 maximum parallel candidates.
pub const MAX_PARALLEL_CANDIDATES: usize = 5_usize;

/// BM25F field weights.
pub const FIELD_WEIGHTS: ExperienceFieldWeights = ExperienceFieldWeights {
    title: 3.0_f64,
    problem_patterns: 2.5_f64,
    keywords: 2.0_f64,
    path: 1.5_f64,
    category: 1.0_f64,
};

/// BM25F field weights tuple.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExperienceFieldWeights {
    /// Title weight.
    pub title: f64,
    /// Problem patterns weight.
    pub problem_patterns: f64,
    /// Keywords weight.
    pub keywords: f64,
    /// Path weight.
    pub path: f64,
    /// Category weight.
    pub category: f64,
}

/// BM25F k1 parameter.
pub const BM25F_K1: f64 = 1.2_f64;
/// BM25F b parameter.
pub const BM25F_B: f64 = 0.75_f64;

/// V1 scoring weights.
pub const SCORING_WEIGHTS: ExperienceScoringWeights = ExperienceScoringWeights {
    problem_patterns: 3.0_f64,
    keywords: 2.0_f64,
    category: 1.5_f64,
    title: 1.0_f64,
    path: 0.5_f64,
};

/// V1 scoring weights tuple.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExperienceScoringWeights {
    /// Problem patterns weight.
    pub problem_patterns: f64,
    /// Keywords weight.
    pub keywords: f64,
    /// Category weight.
    pub category: f64,
    /// Title weight.
    pub title: f64,
    /// Path weight.
    pub path: f64,
}

/// Tier boost multipliers and quality factor.
pub const BOOSTING: ExperienceBoosting = ExperienceBoosting {
    tier_s: 2.0_f64,
    tier_a: 1.5_f64,
    tier_b: 1.2_f64,
    tier_c: 1.0_f64,
    tier_d: 0.8_f64,
    quality_score_factor: 0.01_f64,
};

/// Tier boosting constants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExperienceBoosting {
    /// S multiplier.
    pub tier_s: f64,
    /// A multiplier.
    pub tier_a: f64,
    /// B multiplier.
    pub tier_b: f64,
    /// C multiplier.
    pub tier_c: f64,
    /// D multiplier.
    pub tier_d: f64,
    /// Quality score multiplier.
    pub quality_score_factor: f64,
}

impl ExperienceBoosting {
    /// Multiplier for a tier.
    pub fn for_tier(self, tier: TierLevel) -> f64 {
        match tier {
            TierLevel::S => self.tier_s,
            TierLevel::A => self.tier_a,
            TierLevel::B => self.tier_b,
            TierLevel::C => self.tier_c,
            TierLevel::D => self.tier_d,
        }
    }
}

/// Stage-2 section weights.
pub const SECTION_WEIGHTS: &[(&str, f64)] = &[
    ("场景", 1.5),
    ("关键信号", 2.0),
    ("做法", 1.5),
    ("本质", 1.0),
    ("下次更快", 1.0),
    ("适用边界", 0.5),
    ("证据或例子", 0.8),
];

/// Similarity weights for refine/merge.
pub const SIMILARITY_WEIGHTS: SimilarityWeights = SimilarityWeights {
    scenario: 0.3_f64,
    problem_patterns: 0.25_f64,
    keywords: 0.2_f64,
    solution: 0.15_f64,
    category: 0.1_f64,
};

/// Similarity weight set.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimilarityWeights {
    /// Scenario weight.
    pub scenario: f64,
    /// Problem patterns weight.
    pub problem_patterns: f64,
    /// Keywords weight.
    pub keywords: f64,
    /// Solution weight.
    pub solution: f64,
    /// Category weight.
    pub category: f64,
}

/// Similarity threshold to merge.
pub const SIMILARITY_MERGE_THRESHOLD: f64 = 0.75_f64;
/// Similarity threshold for cross references.
pub const SIMILARITY_OVERLAP_THRESHOLD: f64 = 0.45_f64;

/// Low-quality penalty ladder.
pub const LOW_QUALITY_PENALTY: &[(u32, f64)] = &[
    (0_u32, 0.0_f64),
    (1_u32, -8.0_f64),
    (2_u32, -15.0_f64),
    (3_u32, -22.0_f64),
];

/// Tier thresholds by utility score.
pub const TIER_THRESHOLDS: &[(TierLevel, u32, u32)] = &[
    (TierLevel::S, 85_u32, 100_u32),
    (TierLevel::A, 70_u32, 84_u32),
    (TierLevel::B, 50_u32, 69_u32),
    (TierLevel::C, 30_u32, 49_u32),
    (TierLevel::D, 0_u32, 29_u32),
];

/// Quality score dimensions (total 100).
pub const QUALITY_SCORE_DIMENSIONS: &[(&str, u32)] = &[
    ("reuse_expression", 20_u32),
    ("executability", 20_u32),
    ("evidence_sufficiency", 15_u32),
    ("boundary_clarity", 15_u32),
    ("retrievability", 15_u32),
    ("signal_to_noise", 15_u32),
];

/// Utility score dimensions (total 100).
pub const UTILITY_SCORE_DIMENSIONS: &[(&str, u32)] = &[
    ("effectiveness", 25_u32),
    ("scope", 25_u32),
    ("value_gain", 30_u32),
    ("timeliness", 20_u32),
];

/// Experience frontmatter field whitelist.
pub const EXPERIENCE_FRONTMATTER_FIELDS: &[&str] = &[
    "name",
    "title",
    "description",
    "type",
    "recallCount",
    "category",
    "nature",
    "tier",
    "qualityScore",
    "quality_score",
    "keywords",
    "problemPatterns",
    "problem_patterns",
    "relatedExperiences",
    "updated_at",
];

/// Penalty for a low-quality count.
pub fn low_quality_penalty(count: u32) -> f64 {
    match count {
        0_u32 => 0.0_f64,
        1_u32 => -8.0_f64,
        2_u32 => -15.0_f64,
        _ => -22.0_f64,
    }
}

/// Dream Phase 5 refine instructions exported for later compile-time reuse.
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

/// Build the refine prompt embedding the 7-step instructions and index summary.
pub fn build_refine_prompt(
    memory_dir: &str,
    gate: &str,
    index: &ExperienceIndex,
) -> Result<String, MemoryError> {
    let mut lines = Vec::new();
    lines.push(format!("Memory directory: {memory_dir}"));
    lines.push(format!("Gate reason: {gate}"));
    lines.push(format!("Active entries: {}", index.active_count));
    lines.push(String::new());
    lines.push(REFINE_INSTRUCTIONS.to_owned());
    lines.push(String::new());
    if index.entries.is_empty() {
        lines.push("(no experiences indexed)".to_owned());
    } else {
        for entry in &index.entries {
            lines.push(format!(
                "- {} [{}|{}|{}] quality={} utility={} updatedAt={}",
                entry.filename,
                entry.category.as_str(),
                entry.nature.as_str(),
                entry.tier.as_str(),
                entry.quality_score,
                entry.tier.as_str(),
                entry.updated_at
            ));
        }
    }
    Ok(lines.join("\n"))
}
