//! 已评审的 OpenAPI 基线尚未覆盖的 skill、command 和 slash-command 端点的
//! 传输 DTO。形状与相邻的 `skill` / `command` 模块保持一致，
//! 以便生成的 SDK 风格统一。

/// `GET /skill/detail` 的 query。
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize)]
pub struct SkillDetailQuery {
    pub id: String,
}

/// `POST /slash-command/execute` 的 body。
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct SlashCommandExecuteBody {
    /// 要执行的原始行，例如 `/team:fix 42`。
    pub line: String,
    /// 命令提交 Turn 时必填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 调用方为同一次操作生成的幂等键。响应丢失后用同一个键重试，接纳层会把
    /// 重试识别为首次提交，不会重复提交 Turn。省略时由服务端生成，此时重试
    /// 会被当作新的提交。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// `GET /command/{name}` 和 `DELETE /command/{name}` 的路径参数。
/// 生成器只接受纯字符串 schema，因此这里不加字段文档。
#[derive(schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize)]
pub struct CommandNameParams {
    pub name: String,
}

/// `GET /slash-command` 列出的一条已注册的 `/<name>` 命令。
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

/// `POST /slash-command/execute` 的结果。
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct SlashCommandExecuteResponse {
    /// `text` 直接展示给用户；`submit` 表示内容已作为 Turn 接纳。
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    /// 当 `kind` 为 `submit` 时存在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}
pub type SlashCommandExecuteResponse200 = SlashCommandExecuteResponse;

/// `GET /skill/detail` 的响应：技能元数据及其正文。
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

/// `GET /commands` 的响应。
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct CommandAllResponse {
    pub commands: Vec<core_wire::responses::command::CommandInfo>,
    /// 市场交付之前为空。
    pub market_commands: Vec<core_wire::responses::command::CommandInfo>,
}
pub type CommandAllResponse200 = CommandAllResponse;

/// `DELETE /command/{name}` 的响应。
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
pub struct CommandRemoveResponse {
    pub success: bool,
    pub message: String,
}
pub type CommandRemoveResponse200 = CommandRemoveResponse;
