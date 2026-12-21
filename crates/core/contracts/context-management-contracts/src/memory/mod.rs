//! Core-local memory domain contracts organized by owning memory management plugin.

pub mod common;
pub mod memory_agents;
pub mod memory_auto_experience;
pub mod memory_auto_workspace;
pub mod memory_dream;
pub mod memory_eliminate;
pub mod memory_experience;
pub mod memory_global;
pub mod memory_index;
pub mod memory_index_fts5;
pub mod memory_migration;
pub mod memory_rules;
pub mod memory_stats;
pub mod memory_workspace;

pub use common::{
    DEFAULT_AUTO_COMPACT_THRESHOLD, DEFAULT_CONTEXT_PRESSURE_RATIO, DEFAULT_COOLDOWN_MS,
    DEFAULT_DRAIN_TIMEOUT_MS, DEFAULT_DREAM_MIN_HOURS, DEFAULT_DREAM_MIN_SESSIONS,
    DEFAULT_FORK_IDLE_TIMEOUT_MS, DEFAULT_GATE_CONFIG, DEFAULT_HIGH_DELTA_RATIO,
    DEFAULT_HIGH_DELTA_TOKENS_CAP, DEFAULT_MAX_AGE_DAYS, DEFAULT_MAX_CONSECUTIVE_FAILURES,
    DEFAULT_MAX_FILES, DEFAULT_MEMORY_EXTRACT_INTERVAL, DEFAULT_MIN_RECALL_COUNT,
    DEFAULT_NORMAL_DELTA_RATIO, DEFAULT_NORMAL_DELTA_TOKENS_CAP, DEFAULT_PROTECTION_DAYS,
    DEFAULT_TOOL_CALLS_BETWEEN_EXTRACTIONS, DREAM_TASK_MAX_TURNS, DREAM_TIMEOUT_MS,
    DURABLE_SIGNAL_CLASS_COUNT, DURABLE_SIGNAL_PATTERN_COUNT, EXTRACTOR_ALLOWED_TOOL_NAMES,
    EntrypointTruncation, HOLDER_STALE_MS, IoError, MAX_EXPERIENCES_PER_SESSION, MAX_TRAILING_RUNS,
    MEMORY_SCAN_TIMEOUT_MS, MemoryDeleteEvent, MemoryDeletePayload, MemoryError, MemoryFile,
    MemoryFileInfo, MemoryFirstRecallEvent, MemoryFirstRecallPayload, MemoryFrontmatterType,
    MemoryHeader, MemoryLayer, MemoryRecallEvent, MemoryRecallPayload, MemoryScanResult,
    MemorySearchFirstRecallEvent, MemoryToolCall, MemoryToolDecision, MemoryTranscriptMessage,
    MemoryType, MemoryWriteEvent, MemoryWritePayload, MessageRole, REFINE_INSTRUCTIONS,
    SESSION_CLOSED_DRAIN_TIMEOUT_MS, SESSION_MEMORY_CHAPTERS, SESSION_MEMORY_INIT_TOKENS,
    SESSION_MEMORY_MAX_SECTION_CHARS, SESSION_MEMORY_MAX_SECTION_TOKENS,
    SESSION_MEMORY_MAX_TOTAL_TOKENS, SESSION_MEMORY_TOOL_CALLS, SESSION_MEMORY_UPDATE_TOKENS,
};
pub use memory_agents::{
    AgentMemoryScope, CustomAgentDefinition, MemoryAgentsApi, MemoryAgentsService,
    PendingSnapshotUpdate, SnapshotAction, SnapshotCheckResult, SnapshotMeta, SyncedMeta,
};
pub use memory_auto_experience::{
    ExperienceExtractionState, ExperienceFrontmatter, ExperienceProduct, MemoryAutoExperienceApi,
    MemoryAutoExperienceService, PendingContext,
};
pub use memory_auto_workspace::{
    CircuitBreakerState, CoveredRange, ExtractOptions, ExtractProduct, GateConfigParams,
    GateDecision, GateInput, GateReason, GateResult, GateSignalValues, GateSignalsResult,
    MemoryAutoWorkspaceApi, MemoryAutoWorkspaceService, SessionMemoryTemplate, TriggerSource,
    TruncationResult,
};
pub use memory_dream::{
    DreamActivity, DreamGateDecision, DreamGateReason, DreamPhase, DreamScheduleConfig,
    DreamTaskState, DreamTaskStatus, DreamTurn, MemoryDreamApi, MemoryDreamService,
};
pub use memory_eliminate::{
    EnforceLimitResult, EvictDecision, EvictionConfig, EvictionResult, EvictionStats,
    MemoryEliminateApi, MemoryEliminateService,
};
pub use memory_experience::{
    ExperienceCategory, ExperienceDocument, ExperienceFile, ExperienceFrontmatterMeta,
    ExperienceIndex, ExperienceIndexEntry, ExperienceListItem, ExperienceListResult,
    ExperienceNature, ExperienceRetrieveOptions, FeedbackResult, FeedbackType, LexicalIndex,
    LexicalIndexStats, MemoryExperienceApi, MemoryExperienceFeedbackAppliedEvent,
    MemoryExperienceFeedbackAppliedPayload, MemoryExperienceInjectCompletedEvent,
    MemoryExperienceInjectCompletedPayload, MemoryExperienceService, RankedExperience,
    RelevantSection, RetrievalResult, RetrieveExitReason, TierLevel,
};
pub use memory_global::{MemoryGlobalApi, MemoryGlobalService};
pub use memory_index::{
    FindRelevantMemoriesOptions, MemoryIndex, MemoryIndexApi, MemoryIndexService, RelevantMemory,
    register_index,
};
pub use memory_index_fts5::{Fts5Match, MemoryIndexEntry};
pub use memory_migration::{
    MemoryMigrationApi, MemoryMigrationService, MigrationError, MigrationMapping, MigrationReport,
};
pub use memory_rules::{MemoryRulesApi, MemoryRulesService};
pub use memory_stats::{
    DegradeReason, MemoryStatEntry, MemoryStats, MemoryStatsApi, MemoryStatsService, RecallShape,
};
pub use memory_workspace::{
    MemoryAttachment, MemoryFilesOptions, MemoryFilesQuery, MemoryFilesResult, MemoryWorkspaceApi,
    MemoryWorkspaceService, PrefetchHandle, RelevantMemoriesConfig, ScanOptions, SessionFileType,
    SurfacedMemories,
};

// Session SQLite memory storage ports retained from the shared contract crate.
pub use context_management_external_contracts::memory::{
    MemoryScope, MemorySearchCancellation, MemorySearchResult, MemoryStore, MemoryStoreError,
    MemoryWrite,
};
