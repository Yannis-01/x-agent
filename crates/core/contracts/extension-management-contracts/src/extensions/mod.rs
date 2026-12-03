//! Transport DTOs for the skill, command and slash-command endpoints that the
//! reviewed OpenAPI baseline does not yet cover. Shapes follow the neighbouring
//! `skill` / `command` modules so the generated SDK stays uniform.

/// Query of `GET /skill/detail`.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize)]
pub struct SkillDetailQuery {
    pub id: String,
}

/// Body of `POST /slash-command/execute`.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct SlashCommandExecuteBody {
    /// The raw line to run, e.g. `/team:fix 42`.
    pub line: String,
    /// Required when the command submits a turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Path parameter of `GET /command/{name}` and `DELETE /command/{name}`.
/// The generator only accepts a plain string schema, so no field doc here.
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize)]
pub struct CommandNameParams {
    pub name: String,
}

/// A registered `/<name>` command as listed by `GET /slash-command`.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct SlashCommandInfo {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}
pub type SlashCommandListResponse = Vec<SlashCommandInfo>;
pub type SlashCommandListResponse200 = SlashCommandListResponse;

/// Result of `POST /slash-command/execute`.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct SlashCommandExecuteResponse {
    /// `text` is shown to the user; `submit` means the content was admitted as a turn.
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    /// Present when `kind` is `submit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}
pub type SlashCommandExecuteResponse200 = SlashCommandExecuteResponse;

/// Response of `GET /skill/detail`: the skill's metadata plus its content.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct SkillDetail {
    pub info: crate::responses::skill::SkillInfo,
    pub content: String,
    pub truncated: bool,
    pub original_lines: u64,
    pub original_chars: u64,
}
pub type SkillDetailResponse200 = SkillDetail;

/// Response of `GET /command/all`.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct CommandAllResponse {
    pub commands: Vec<core_wire::responses::command::CommandInfo>,
    /// Empty until the marketplace is delivered.
    pub market_commands: Vec<core_wire::responses::command::CommandInfo>,
}
pub type CommandAllResponse200 = CommandAllResponse;

/// Response of `DELETE /command/{name}`.
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct CommandRemoveResponse {
    pub success: bool,
    pub message: String,
}
pub type CommandRemoveResponse200 = CommandRemoveResponse;
