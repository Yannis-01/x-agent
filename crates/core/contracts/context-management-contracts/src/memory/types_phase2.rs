//! Memory phase 2 data types shared by the global, rules, agents, experience and migration plugins.

use serde::{Deserialize, Serialize};
/// Agent memory scope (`user`, `project`, `local`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentMemoryScope {
    /// Cross-project user memory.
    User,
    /// Team-shared project memory.
    Project,
    /// Machine-local project memory.
    Local,
}

impl AgentMemoryScope {
    /// Canonical lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }

    /// Parse a scope string case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "project" => Some(Self::Project),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// Agent memory snapshot action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotAction {
    /// No operation.
    None,
    /// First-time initialization from snapshot.
    Initialize,
    /// Snapshot is newer and should prompt update.
    PromptUpdate,
}

/// Result of checking a project agent memory snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCheckResult {
    /// Decided action.
    pub action: SnapshotAction,
    /// Snapshot `updatedAt` timestamp when action is not `none`.
    pub snapshot_timestamp: Option<String>,
}

impl Default for SnapshotCheckResult {
    fn default() -> Self {
        Self {
            action: SnapshotAction::None,
            snapshot_timestamp: None,
        }
    }
}

/// Project snapshot metadata (`snapshot.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    /// Snapshot timestamp.
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

/// Local sync metadata (`.snapshot-synced.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedMeta {
    /// Last synchronized snapshot timestamp.
    #[serde(rename = "syncedFrom")]
    pub synced_from: String,
}

/// Pending snapshot update marker on a custom agent definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSnapshotUpdate {
    /// New snapshot timestamp.
    pub snapshot_timestamp: String,
}

/// Custom agent definition subset related to memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgentDefinition {
    /// Agent type identifier.
    pub agent_type: String,
    /// Memory scope declared by the agent.
    pub memory: Option<AgentMemoryScope>,
    /// Pending snapshot update marker.
    pub pending_snapshot_update: Option<PendingSnapshotUpdate>,
}

/// Experience category (seven fixed kinds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExperienceCategory {
    /// Coding patterns.
    CodingPattern,
    /// Architecture decisions.
    Architecture,
    /// Debugging findings.
    Debugging,
    /// Testing practices.
    Testing,
    /// Workflow improvements.
    Workflow,
    /// Build and environment issues.
    BuildEnv,
    /// Agent operations.
    AgentOps,
}

impl ExperienceCategory {
    /// Canonical kebab-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CodingPattern => "coding-pattern",
            Self::Architecture => "architecture",
            Self::Debugging => "debugging",
            Self::Testing => "testing",
            Self::Workflow => "workflow",
            Self::BuildEnv => "build-env",
            Self::AgentOps => "agent-ops",
        }
    }

    /// Parse a category string case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "coding-pattern" | "coding_pattern" | "codingpattern" => Some(Self::CodingPattern),
            "architecture" => Some(Self::Architecture),
            "debugging" => Some(Self::Debugging),
            "testing" => Some(Self::Testing),
            "workflow" => Some(Self::Workflow),
            "build-env" | "build_env" | "buildenv" => Some(Self::BuildEnv),
            "agent-ops" | "agent_ops" | "agentops" => Some(Self::AgentOps),
            _ => None,
        }
    }
}

/// Experience nature (orthogonal to category).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExperienceNature {
    /// Pitfall to avoid.
    Pitfall,
    /// Reusable technique.
    Technique,
    /// Decision record.
    Decision,
    /// Methodology.
    Methodology,
}

impl ExperienceNature {
    /// Canonical lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pitfall => "pitfall",
            Self::Technique => "technique",
            Self::Decision => "decision",
            Self::Methodology => "methodology",
        }
    }

    /// Parse a nature string case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pitfall" => Some(Self::Pitfall),
            "technique" => Some(Self::Technique),
            "decision" => Some(Self::Decision),
            "methodology" => Some(Self::Methodology),
            _ => None,
        }
    }
}

/// Experience tier level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TierLevel {
    /// S tier (utility 85-100).
    S,
    /// A tier (utility 70-84).
    A,
    /// B tier (utility 50-69).
    B,
    /// C tier (utility 30-49).
    C,
    /// D tier (utility 0-29).
    D,
}

impl TierLevel {
    /// Canonical uppercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::S => "S",
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
        }
    }

    /// Parse a tier letter case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_uppercase().as_str() {
            "S" => Some(Self::S),
            "A" => Some(Self::A),
            "B" => Some(Self::B),
            "C" => Some(Self::C),
            "D" => Some(Self::D),
            _ => None,
        }
    }

    /// Retrieval tier boost multiplier.
    pub fn boost_factor(self) -> f64 {
        match self {
            Self::S => 2.0_f64,
            Self::A => 1.5_f64,
            Self::B => 1.2_f64,
            Self::C => 1.0_f64,
            Self::D => 0.8_f64,
        }
    }

    /// Map a utility score (0-100) to a tier.
    pub fn from_utility_score(score: u32) -> Self {
        match score {
            85..=100 => Self::S,
            70..=84 => Self::A,
            50..=69 => Self::B,
            30..=49 => Self::C,
            _ => Self::D,
        }
    }
}

/// Experience index entry shared by `_experienceIndex.json` and `lexical-v1.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperienceIndexEntry {
    /// Unique experience filename.
    pub filename: String,
    /// Display title.
    pub title: String,
    /// Experience category.
    pub category: ExperienceCategory,
    /// Experience nature.
    pub nature: ExperienceNature,
    /// Experience tier.
    pub tier: TierLevel,
    /// Quality score (0-100).
    #[serde(alias = "quality_score")]
    pub quality_score: f64,
    /// Retrieval keywords.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Problem patterns.
    #[serde(default, alias = "problem_patterns")]
    pub problem_patterns: Vec<String>,
    /// Dual-format timestamp: legacy string or V2 epoch milliseconds.
    #[serde(alias = "updated_at")]
    pub updated_at: serde_json::Value,
    /// Low-quality recall count (negative feedback increment).
    #[serde(default, alias = "low_quality_recall_count")]
    pub low_quality_recall_count: u32,
    /// Positive feedback marker.
    #[serde(default, alias = "positive_feedback")]
    pub positive_feedback: bool,
}

/// Experience index (`_experienceIndex.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperienceIndex {
    /// Last update timestamp.
    #[serde(alias = "last_updated")]
    pub last_updated: String,
    /// Last refine timestamp.
    #[serde(alias = "last_refined")]
    pub last_refined: Option<String>,
    /// Active entry count.
    #[serde(alias = "active_count")]
    pub active_count: u32,
    /// Archived entry count.
    #[serde(alias = "archived_count")]
    pub archived_count: u32,
    /// Index entries.
    #[serde(default)]
    pub entries: Vec<ExperienceIndexEntry>,
    /// Internal corruption marker, never persisted.
    #[serde(skip)]
    pub corrupted: bool,
}

/// Lexical statistics for BM25F scoring.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LexicalIndexStats {
    /// Document frequency per term.
    #[serde(default)]
    pub df: std::collections::HashMap<String, u32>,
    /// Average token length per field.
    #[serde(default, alias = "avg_field_length")]
    pub avg_field_length: std::collections::HashMap<String, f64>,
    /// Total indexed entries.
    #[serde(default, alias = "total_entries")]
    pub total_entries: u32,
}

/// Lexical index (`lexical-v1.json`) with flattened statistics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LexicalIndex {
    /// Last update timestamp.
    #[serde(alias = "last_updated")]
    pub last_updated: String,
    /// Last refine timestamp.
    #[serde(alias = "last_refined")]
    pub last_refined: Option<String>,
    /// Active entry count.
    #[serde(alias = "active_count")]
    pub active_count: u32,
    /// Archived entry count.
    #[serde(alias = "archived_count")]
    pub archived_count: u32,
    /// Index entries.
    #[serde(default)]
    pub entries: Vec<ExperienceIndexEntry>,
    /// Document frequency per term.
    #[serde(default)]
    pub df: std::collections::HashMap<String, u32>,
    /// Average token length per field.
    #[serde(default, alias = "avg_field_length")]
    pub avg_field_length: std::collections::HashMap<String, f64>,
    /// Total indexed entries.
    #[serde(default, alias = "total_entries")]
    pub total_entries: u32,
    /// Internal corruption marker, never persisted.
    #[serde(skip)]
    pub corrupted: bool,
}

/// Loaded experience document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperienceDocument {
    /// Filename relative to the memory directory.
    pub filename: String,
    /// Full document text.
    pub content: String,
}

/// Relevant section extracted from an experience document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelevantSection {
    /// Section heading.
    pub heading: String,
    /// Section content.
    pub content: String,
}

/// Ranked experience returned by retrieval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedExperience {
    /// Loaded document.
    pub experience: ExperienceDocument,
    /// Final score.
    pub score: f64,
    /// Guidance summary line.
    pub guidance_summary: String,
    /// Full ordered sections when V2 injection is enabled.
    pub sections: Option<Vec<RelevantSection>>,
}

/// Retrieval exit reason telemetry code (0-6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetrieveExitReason {
    /// Empty or insufficient query.
    #[default]
    EmptyQuery,
    /// No usable index.
    EmptyIndex,
    /// Stage 1 timeout.
    TimeoutStage1,
    /// No candidates after filtering.
    NoCandidates,
    /// Stage 2 timeout (also V2 total timeout).
    TimeoutStage2,
    /// Successful retrieval.
    Success,
    /// Internal error.
    Error,
}

impl RetrieveExitReason {
    /// Numeric telemetry code 0-6.
    pub fn code(self) -> u8 {
        match self {
            Self::EmptyQuery => 0_u8,
            Self::EmptyIndex => 1_u8,
            Self::TimeoutStage1 => 2_u8,
            Self::NoCandidates => 3_u8,
            Self::TimeoutStage2 => 4_u8,
            Self::Success => 5_u8,
            Self::Error => 6_u8,
        }
    }
}

/// Experience retrieval result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RetrievalResult {
    /// Ranked experiences.
    pub experiences: Vec<RankedExperience>,
    /// True when no experience is returned.
    pub is_empty: bool,
    /// Telemetry exit reason.
    pub exit_reason: RetrieveExitReason,
    /// Stage 1 candidate count.
    pub stage1_candidates: usize,
}

/// Optional context for experience retrieval.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperienceRetrieveOptions {
    /// Last error signature for reflection boost.
    pub error_signature: Option<String>,
}

/// Feedback polarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedbackType {
    /// Positive feedback.
    Positive,
    /// Negative feedback.
    Negative,
}

impl FeedbackType {
    /// Canonical lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Positive => "positive",
            Self::Negative => "negative",
        }
    }
}

/// Feedback detection result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackResult {
    /// Detected feedback type.
    pub feedback_type: FeedbackType,
    /// Pattern identifier that matched.
    pub matched_pattern: String,
    /// Target filenames populated by `apply_feedback`.
    #[serde(default)]
    pub target_files: Vec<String>,
}

/// Experience list item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperienceListItem {
    /// Filename.
    pub filename: String,
    /// Title.
    pub title: String,
    /// Category.
    pub category: ExperienceCategory,
    /// Nature.
    pub nature: ExperienceNature,
    /// Tier.
    pub tier: TierLevel,
    /// Quality score.
    pub quality_score: f64,
    /// Low-quality recall count.
    pub low_quality_recall_count: u32,
    /// Updated at dual-format value.
    pub updated_at: serde_json::Value,
}

/// Paginated experience list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperienceListResult {
    /// Files in this page.
    pub files: Vec<ExperienceListItem>,
    /// Total files before pagination.
    pub total: u32,
    /// Offset.
    pub offset: u32,
    /// Optional limit.
    pub limit: Option<u32>,
    /// Whether more files remain.
    pub has_more: bool,
}

/// Experience frontmatter metadata view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperienceFrontmatterMeta {
    /// Title.
    pub title: String,
    /// Description.
    pub description: String,
    /// Category.
    pub category: ExperienceCategory,
    /// Nature.
    pub nature: ExperienceNature,
    /// Tier.
    pub tier: TierLevel,
    /// Quality score.
    pub quality_score: f64,
    /// Keywords.
    pub keywords: Vec<String>,
    /// Problem patterns.
    pub problem_patterns: Vec<String>,
    /// Updated timestamp.
    pub updated_at: serde_json::Value,
}

/// Full experience file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExperienceFile {
    /// Filename.
    pub filename: String,
    /// Parsed frontmatter metadata.
    pub frontmatter: ExperienceFrontmatterMeta,
    /// Full text including frontmatter.
    pub content: String,
}

/// Migration error entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationError {
    /// Source path.
    pub path: String,
    /// Error detail (truncated to 200 chars).
    pub error: String,
}

/// Migration mapping detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationMapping {
    /// Source directory path.
    pub source_path: String,
    /// Target file path.
    pub target_path: String,
    /// Source memory type.
    pub memory_type: String,
    /// Legacy frontmatter type.
    pub legacy_type: String,
    /// Title.
    pub title: String,
}

/// Migration report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    /// Successfully migrated entries.
    pub migrated_count: u32,
    /// Skipped entries.
    pub skipped_count: u32,
    /// Per-entry errors.
    pub errors: Vec<MigrationError>,
    /// Mappings.
    pub mappings: Vec<MigrationMapping>,
}
