//! memory-auto-workspace gate, coverage, extraction and session memory types.

use serde::{Deserialize, Serialize};

use crate::memory::common::constants::{
    DEFAULT_CONTEXT_PRESSURE_RATIO, DEFAULT_COOLDOWN_MS, DEFAULT_HIGH_DELTA_RATIO,
    DEFAULT_HIGH_DELTA_TOKENS_CAP, DEFAULT_MEMORY_EXTRACT_INTERVAL, DEFAULT_NORMAL_DELTA_RATIO,
    DEFAULT_NORMAL_DELTA_TOKENS_CAP, DEFAULT_TOOL_CALLS_BETWEEN_EXTRACTIONS,
    SESSION_MEMORY_CHAPTERS, SESSION_MEMORY_MAX_SECTION_TOKENS, SESSION_MEMORY_MAX_TOTAL_TOKENS,
};
use crate::memory::common::types::MemoryTranscriptMessage;

/// Gate decision enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateDecision {
    /// Do not start extraction.
    Skip,
    /// Start extraction asynchronously.
    Enqueue,
    /// Must start extraction (compact pre-attempt).
    HardAttempt,
}

/// Gate decision reasons (15 items mapped from the design).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateReason {
    GateDisabled,
    NoEligibleDelta,
    OrdinaryDisabled,
    Cooldown,
    BelowThreshold,
    HighDelta,
    DurableSignal,
    TaskBoundary,
    ContextPressure,
    ToolCallsEnough,
    FixedRound,
    BelowFixedRound,
    CompactTrigger,
    InternalError,
    CircuitBreaker,
}

impl GateReason {
    /// Canonical snake_case reason label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GateDisabled => "gate_disabled",
            Self::NoEligibleDelta => "no_eligible_delta",
            Self::OrdinaryDisabled => "ordinary_disabled",
            Self::Cooldown => "cooldown",
            Self::BelowThreshold => "below_threshold",
            Self::HighDelta => "high_delta",
            Self::DurableSignal => "durable_signal",
            Self::TaskBoundary => "task_boundary",
            Self::ContextPressure => "context_pressure",
            Self::ToolCallsEnough => "tool_calls_enough",
            Self::FixedRound => "fixed_round",
            Self::BelowFixedRound => "below_fixed_round",
            Self::CompactTrigger => "compact_trigger",
            Self::InternalError => "internal_error",
            Self::CircuitBreaker => "circuit_breaker",
        }
    }
}

/// Gate signal values recorded in the gate result and telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateSignalValues {
    /// Eligible delta token estimate.
    pub delta_tokens: i64,
    /// Context pressure ratio.
    pub context_pressure_ratio: f64,
    /// Matched signal type label.
    pub signal_type: String,
}

/// Trigger source of a gate decision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerSource {
    /// Normal turn end.
    #[default]
    OrdinaryTurn,
    /// Compact boundary.
    Compact,
}

/// Gate configuration parameters (merged from `autoMemoryGate` and top-level settings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateConfigParams {
    /// Adaptive gate switch; false uses fixed N rounds.
    pub adaptive_gate_enabled: bool,
    /// Ordinary turn extraction switch.
    pub ordinary_turn_extraction_enabled: bool,
    /// Compact hard-attempt switch (caller-owned in design).
    pub compact_hard_attempt_enabled: bool,
    /// Cooldown in milliseconds.
    pub cooldown_ms: i64,
    /// Context pressure ratio.
    pub context_pressure_ratio: f64,
    /// Tool calls between extractions threshold.
    pub tool_calls_between_extractions: i32,
    /// Compact barrier timeout in milliseconds (0 = non-blocking).
    pub compact_barrier_timeout_ms: i64,
    /// Normal delta ratio.
    pub normal_delta_ratio: f64,
    /// High delta ratio.
    pub high_delta_ratio: f64,
    /// Normal delta tokens cap.
    pub normal_delta_tokens_cap: i64,
    /// High delta tokens cap.
    pub high_delta_tokens_cap: i64,
    /// Computed normal delta token threshold.
    pub normal_delta_tokens: i64,
    /// Computed high delta token threshold.
    pub high_delta_tokens: i64,
    /// Fixed-round interval from top-level `memoryExtractInterval`.
    pub memory_extract_interval: i32,
}

impl Default for GateConfigParams {
    fn default() -> Self {
        Self {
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
        }
    }
}

impl GateConfigParams {
    /// Compute normal/high thresholds from the effective auto compact threshold.
    pub fn compute_thresholds(&mut self, auto_compact_threshold: i64) {
        let threshold = if auto_compact_threshold > 0_i64 {
            auto_compact_threshold
        } else {
            crate::memory::common::constants::DEFAULT_AUTO_COMPACT_THRESHOLD
        };
        let normal = ((threshold as f64) * self.normal_delta_ratio).floor() as i64;
        let high = ((threshold as f64) * self.high_delta_ratio).floor() as i64;
        self.normal_delta_tokens = normal.min(self.normal_delta_tokens_cap);
        self.high_delta_tokens = high.min(self.high_delta_tokens_cap);
    }

    /// Structural validation used by the gate's internal-error branch.
    pub fn is_valid(&self) -> bool {
        self.cooldown_ms > 0_i64
            && self.context_pressure_ratio.is_finite()
            && self.context_pressure_ratio > 0.0_f64
            && self.context_pressure_ratio <= 1.0_f64
            && self.tool_calls_between_extractions > 0_i32
            && self.compact_barrier_timeout_ms >= 0_i64
            && self.normal_delta_ratio.is_finite()
            && self.normal_delta_ratio > 0.0_f64
            && self.normal_delta_ratio <= 1.0_f64
            && self.high_delta_ratio.is_finite()
            && self.high_delta_ratio > 0.0_f64
            && self.high_delta_ratio <= 1.0_f64
            && self.normal_delta_tokens_cap > 0_i64
            && self.high_delta_tokens_cap > 0_i64
            && self.memory_extract_interval > 0_i32
    }
}

/// Gate input snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateInput {
    /// Eligible delta messages.
    pub eligible_delta: Vec<MemoryTranscriptMessage>,
    /// Eligible delta token estimate.
    pub delta_tokens: i64,
    /// Context pressure ratio.
    pub context_pressure_ratio: f64,
    /// Whether a durable signal matched.
    pub has_durable_signal: bool,
    /// Whether a task boundary matched.
    pub has_task_boundary: bool,
    /// Whether enough tool calls happened.
    pub tool_calls_enough: bool,
    /// Optional explicit context-pressure signal.
    #[serde(default)]
    pub context_pressure_high: Option<bool>,
    /// Whether cooldown elapsed.
    pub cooldown_elapsed: bool,
    /// Trigger source.
    pub trigger_source: TriggerSource,
    /// Gate configuration.
    pub config: GateConfigParams,
    /// Turns since last extraction.
    pub turns_since_last_extraction: u32,
    /// Whether the circuit breaker is currently open.
    #[serde(default)]
    pub breaker_active: bool,
    /// Whether the gate itself is enabled.
    #[serde(default = "default_true")]
    pub gate_enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for GateInput {
    fn default() -> Self {
        Self {
            eligible_delta: Vec::new(),
            delta_tokens: 0_i64,
            context_pressure_ratio: 0.0_f64,
            has_durable_signal: false,
            has_task_boundary: false,
            tool_calls_enough: false,
            context_pressure_high: None,
            cooldown_elapsed: true,
            trigger_source: TriggerSource::OrdinaryTurn,
            config: GateConfigParams::default(),
            turns_since_last_extraction: 0_u32,
            breaker_active: false,
            gate_enabled: true,
        }
    }
}

/// Gate result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateResult {
    /// Gate decision.
    pub decision: GateDecision,
    /// Gate reason.
    pub reason: GateReason,
    /// Signal values.
    pub signals: GateSignalValues,
}

/// Gate signal computation result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateSignalsResult {
    /// Whether context pressure is high.
    pub context_pressure_high: bool,
    /// Whether a durable signal matched.
    pub has_durable_signal: bool,
    /// Whether a task boundary matched.
    pub has_task_boundary: bool,
    /// Whether tool call count reached the threshold.
    pub tool_calls_enough: bool,
}

/// Covered range state for one session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoveredRange {
    /// Independent start/end UUID pairs (append-only, not merged).
    pub ranges: Vec<(String, String)>,
    /// Cursor UUID.
    pub cursor_uuid: Option<String>,
}

/// Extraction trigger options.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractOptions {
    /// Trigger source (ordinary turn / compact).
    pub trigger_source: TriggerSource,
    /// Reserved abort flag mirroring the cancellation token.
    pub abort: bool,
}

/// Extraction product.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractProduct {
    /// Written memory file paths.
    pub written_files: Vec<String>,
    /// MEMORY.md pointer line update.
    pub entrypoint_update: Option<String>,
    /// memory_saved system message text.
    pub system_message: Option<String>,
}

/// Circuit breaker state for one session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitBreakerState {
    /// Consecutive non-abort failures.
    pub consecutive_failures: u32,
    /// Breaker trip timestamp in Unix milliseconds.
    pub breaker_tripped_at: Option<i64>,
}

/// Session memory template descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMemoryTemplate {
    /// Fixed 10 chapter headings.
    pub sections: Vec<String>,
    /// Max characters per section.
    pub max_section_length: u32,
    /// Max total tokens.
    pub max_total_tokens: u32,
}

impl Default for SessionMemoryTemplate {
    fn default() -> Self {
        Self {
            sections: SESSION_MEMORY_CHAPTERS
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            max_section_length: SESSION_MEMORY_MAX_SECTION_TOKENS * 4_u32,
            max_total_tokens: SESSION_MEMORY_MAX_TOTAL_TOKENS,
        }
    }
}

/// Truncation result for session memory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruncationResult {
    /// Truncated content.
    pub truncated_content: String,
    /// Whether truncation happened.
    pub was_truncated: bool,
}
