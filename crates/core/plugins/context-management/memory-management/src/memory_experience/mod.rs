//! Experience memory plugin.
//!
//! Owns experience indexes, V1/V2 two-stage retrieval, feedback detection and
//! per-turn experience prefetch/attachment injection.

pub(crate) mod config;
pub(crate) mod constants;
pub(crate) mod env_access;
pub(crate) mod experience;
pub(crate) mod feedback;
pub(crate) mod frontmatter;
pub(crate) mod index;
pub(crate) mod prefetch;
pub(crate) mod preprocess;
pub(crate) mod retrieval;
pub(crate) mod telemetry;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_experience::MemoryExperiencePlugin;
pub use crate::plugin::{Activation, Factory};
pub use config::MemoryExperienceConfig;
pub use constants::{
    BM25F_B, BM25F_K1, BOOSTING, EXPERIENCE_FRONTMATTER_FIELDS, ExperienceBoosting,
    ExperienceFieldWeights, ExperienceScoringWeights, FIELD_WEIGHTS, INJECT_BUDGET_MS,
    INJECT_TOKEN_BUDGET, LOW_QUALITY_HIT_THRESHOLD, LOW_QUALITY_PENALTY, MAX_PARALLEL_CANDIDATES,
    MIN_DECAY_RATIO, MIN_FINAL_SCORE, MIN_STAGE1_SCORE, QUALITY_SCORE_DIMENSIONS,
    REFINE_INSTRUCTIONS, RETRIEVAL_TIMEOUT_MS, RETRIEVAL_V2_TIMEOUT_MS, SCORING_WEIGHTS,
    SECTION_WEIGHTS, SIMILARITY_MERGE_THRESHOLD, SIMILARITY_OVERLAP_THRESHOLD, SIMILARITY_WEIGHTS,
    STAGE1_BUDGET_MS, STAGE2_BUDGET_MS, STRONG_MATCH_THRESHOLD, SimilarityWeights, TIER_THRESHOLDS,
    UTILITY_SCORE_DIMENSIONS, build_refine_prompt, low_quality_penalty,
};
pub use experience::{
    MemoryExperience, MemoryExperienceEventEmitter, NoopMemoryExperienceEventEmitter,
    is_memory_recall_v2_enabled,
};
pub use feedback::{
    POSITIVE_PATTERNS, STRONG_NEGATIVE_PATTERNS, WEAK_NEGATIVE_PATTERNS, apply_to_index,
    detect_feedback,
};
pub use frontmatter::{
    ParsedExperience, build_legacy_entry, build_v2_entry, parse_experience_frontmatter,
};
pub use index::{
    compute_index_stats, is_index_corrupted, read_experience_index, read_lexical_index,
    rebuild_experience_index, rebuild_index,
};
pub use prefetch::{
    ATTACHMENT_RELEVANT_EXPERIENCES, derive_last_error_signature, is_greeting_query,
    is_main_query_source, is_non_technical_query, parse_recall_v2_flag,
    relevant_experiences_attachment, should_prefetch_experience,
};
pub use preprocess::{
    PreprocessedQuery, SYNONYM_GROUPS, detect_strong_signal, expand_synonyms,
    extract_strong_signals, preprocess_query, tokenize_field, tokenize_text,
};
pub use retrieval::{guidance_summary, parse_sections, render_injection, retrieve_v1, retrieve_v2};
pub use telemetry::{
    ExperiencePrefetchCollectedTelemetry, ExperienceRetrieveTelemetry,
    emit_prefetch_collected_telemetry, emit_retrieve_telemetry, prefetch_collected_telemetry,
    retrieve_telemetry,
};
