use crate::{Auth, Response, SdkContract};

/// `GET /session/{sessionID}/media/{type}/{mediaID}` 的路径参数。
#[derive(Clone, Debug, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SessionMediaGetPath {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "type")]
    pub media_type: String,
    #[serde(rename = "mediaID")]
    pub media_id: String,
}

/// `GET /session/{sessionID}/media` 的路径参数。
#[derive(Clone, Debug, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SessionMediaListPath {
    #[serde(rename = "sessionID")]
    pub session_id: String,
}

/// `GET /session/{sessionID}/media` 的查询参数。
#[derive(
    Clone, Debug, Default, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize,
)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SessionMediaListQuery {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

/// 一条媒体元信息。
#[derive(Clone, Debug, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SessionMediaItem {
    /// 完整媒体 URI。
    pub path: String,
    /// 媒体类别。
    #[serde(rename = "type")]
    pub media_type: String,
    /// 内容子类型。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// 载荷字节数。
    pub size_bytes: f64,
    /// 创建时间（Unix 毫秒）。
    pub created_at_ms: f64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_ms: f64,
}

/// 媒体列表。
#[derive(Clone, Debug, PartialEq, schemars::JsonSchema, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct SessionMediaListResponse {
    /// 当前会话的媒体。
    pub items: Vec<SessionMediaItem>,
}

/// `GET /session/{sessionID}/media/{type}/{mediaID}` — 读取一条媒体的元信息。
pub const SESSION_MEDIA_GET: SdkContract = SdkContract::v2("session.media.get")
    .get("/session/{sessionID}/media/{type}/{mediaID}")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionMediaGetPath>()
    .tags(&["session", "media"])
    .summary("读取会话媒体元信息")
    .returns(Response::json::<SessionMediaItem>(
        200,
        "SessionMediaItem",
        "会话媒体元信息",
    ));

/// `GET /session/{sessionID}/media` — 列出会话媒体元信息。
pub const SESSION_MEDIA_LIST: SdkContract = SdkContract::v2("session.media.list")
    .get("/session/{sessionID}/media")
    .internal()
    .auth(Auth::scope("sessions:read"))
    .path_params::<SessionMediaListPath>()
    .query::<SessionMediaListQuery>()
    .tags(&["session", "media"])
    .summary("列出会话媒体元信息")
    .returns(Response::json::<SessionMediaListResponse>(
        200,
        "SessionMediaListResponse",
        "会话媒体列表",
    ));
