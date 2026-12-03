//! Transport DTOs of the skill, command and slash-command SDK endpoints.
//!
//! Kept in this crate (not core-wire) because they belong to the
//! business plugins that serve them. extension-management-contracts holds
//! the separately designed OpenAPI skill DTOs; the two sets are distinct.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SlashCommandDescriptorResponse {
    pub name: String,
    pub description: String,
    pub aliases: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SlashCommandListResponse {
    pub commands: Vec<SlashCommandDescriptorResponse>,
}

/// A raw `/name args` line. The server parses and dispatches it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SlashCommandExecuteRequest {
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SlashCommandExecuteResponse {
    /// `text` is shown to the user; `submit` means the content was admitted
    /// as a user turn and the client should follow it through the event stream.
    #[serde(rename = "type")]
    pub result_type: String,
    pub content: String,
    /// Present when `result_type` is `submit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

/// Transport view of an asset's scope. `project` overrides `user` when both
/// provide the same name. Mirrors `core_contracts::ExtensionScope` without a
/// dependency on the contracts crate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionScopeView {
    User,
    Project,
}
// ---------------------------------------------------------------------------
// Skills (SDK). Paths and URLs follow the Agent-extension detailed design.
// ---------------------------------------------------------------------------

/// One skill as returned by `GET /api/v1/skills` and nested in other responses.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillView {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub scope: ExtensionScopeView,
    pub enabled: bool,
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillListResponse {
    pub skills: Vec<SkillView>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillEnableRequest {
    /// `on` (default), `name-only` or `user-only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillStateResponse {
    pub skill: SkillView,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillExistsResponse {
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<SkillView>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillValidateRequest {
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ValidationIssue {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub issues: Vec<ValidationIssue>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillValidateResponse {
    pub report: ValidationReport,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SkillDetailResponse {
    pub skill: SkillView,
    pub content: String,
    pub truncated: bool,
    pub original_lines: usize,
    pub original_chars: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DeleteReceipt {
    pub success: bool,
}

// ---------------------------------------------------------------------------
// Commands (SDK).
// ---------------------------------------------------------------------------

/// One command asset as returned by `GET /api/v1/commands` and `/commands/all`.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CommandView {
    pub name: String,
    pub description: String,
    pub scope: ExtensionScopeView,
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CommandListResponse {
    pub commands: Vec<CommandView>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CommandAllResponse {
    pub commands: Vec<CommandView>,
    /// Placeholder: market commands are not available in this delivery.
    pub market_commands: Vec<CommandView>,
}
