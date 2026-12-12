//! Contracts of the `tool_deferred_discovery` plugin: the pure mode rules
//! behind its environment driven implementation, and the context window port
//! that implementation reads.
//!
//! The deferral policy port itself lives with the query switch it controls, in
//! `tool-execution-contracts`. The tool runtime consumes that port and never
//! depends on this crate.

#![warn(missing_docs)]

use core_contracts::{ModelRef, SessionId};
pub use tool_execution_contracts::{DeferralContext, ToolDeferralPolicy};

/// The name of the environment variable that selects the deferral mode.
pub const ENABLE_TOOL_SEARCH: &str = "ENABLE_TOOL_SEARCH";
/// The name of the environment variable that forces every beta feature off.
pub const DISABLE_EXPERIMENTAL_BETAS: &str = "CODEAGENT3_DISABLE_EXPERIMENTAL_BETAS";
/// Percentage of the context window at which auto mode starts deferring.
pub const DEFAULT_AUTO_PERCENT: u8 = 10;

/// How deferrable tools are surfaced to the model in one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSearchMode {
    /// Every deferrable tool is deferred, whatever its volume.
    Always,
    /// Deferrable tools are deferred once their volume reaches the threshold.
    Auto,
    /// No tool is deferred; every authorized tool is listed inline.
    Standard,
}

/// Reads the effective context window of a model, in tokens.
pub trait ContextWindowReader: Send + Sync {
    /// Returns the window size, or `None` when it cannot be determined.
    fn effective_context_window(&self, session_id: &SessionId, model: &ModelRef) -> Option<u64>;
}

/// Resolves the deferral mode from the two environment variable values.
///
/// `None` means the variable is unset. The kill switch wins over every value of
/// `ENABLE_TOOL_SEARCH`.
pub fn resolve_mode(
    enable_tool_search: Option<&str>,
    disable_betas: Option<&str>,
) -> ToolSearchMode {
    if is_env_truthy(disable_betas) {
        return ToolSearchMode::Standard;
    }
    let auto_percent = enable_tool_search.and_then(parse_auto_percent);
    match auto_percent {
        Some(0) => return ToolSearchMode::Always,
        Some(100) => return ToolSearchMode::Standard,
        _ => {}
    }
    if is_auto_mode(enable_tool_search) {
        return ToolSearchMode::Auto;
    }
    if is_env_truthy(enable_tool_search) {
        return ToolSearchMode::Always;
    }
    if is_env_defined_falsy(enable_tool_search) {
        return ToolSearchMode::Standard;
    }
    ToolSearchMode::Always
}

/// Returns the auto threshold in percent, clamped to 0-100.
pub fn auto_percent(enable_tool_search: Option<&str>) -> u8 {
    match enable_tool_search {
        None | Some("") => DEFAULT_AUTO_PERCENT,
        Some("auto") => DEFAULT_AUTO_PERCENT,
        Some(value) => parse_auto_percent(value).unwrap_or(DEFAULT_AUTO_PERCENT),
    }
}

/// Returns `true` when the deferrable volume reaches the auto threshold.
///
/// The threshold is `window * percent / 100` with integer division.
pub fn auto_enabled(deferrable_chars: u64, context_window: u64, percent: u8) -> bool {
    let threshold = context_window.saturating_mul(u64::from(percent)) / 100;
    deferrable_chars >= threshold
}

fn parse_auto_percent(value: &str) -> Option<u8> {
    let rest = value.strip_prefix("auto:")?;
    let (negative, digits) = match rest.as_bytes().first() {
        Some(b'-') => (true, &rest[1..]),
        Some(b'+') => (false, &rest[1..]),
        _ => (false, rest),
    };
    let end = digits
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(digits.len());
    let parsed = digits[..end].parse::<u32>().ok()?;
    Some(if negative { 0 } else { parsed.min(100) as u8 })
}

fn is_auto_mode(value: Option<&str>) -> bool {
    value.is_some_and(|value| value == "auto" || value.starts_with("auto:"))
}

fn is_env_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn is_env_defined_falsy(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        !value.is_empty()
            && matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
    })
}
