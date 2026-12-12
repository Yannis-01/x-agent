//! session-media 的契约类型声明。
//!
//! 本模块只声明数据结构与错误，不承载解析、校验或过滤等实现；这些实现位于
//! `codeagent-plugin-session-management` 的 `session_media` 组件。

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 媒体 ID 的最大长度。
pub const MEDIA_ID_MAX_LENGTH: usize = 128;

/// 媒体子类型的最大长度。
pub const MEDIA_SUBTYPE_MAX_LENGTH: usize = 64;

/// 媒体类别。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    /// 图片。
    Image,
    /// 视频。
    Video,
    /// 音频。
    Audio,
    /// 普通文本或二进制附件。
    Plain,
    /// 复杂结构化数据。
    Application,
}

/// 媒体 URI：`session-media://<sid>/<type>/<id>`。
///
/// 契约层只把它当作不透明字符串；补全会话、解析与校验都在实现侧完成。
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MediaPath(pub String);

/// 媒体元信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaMeta {
    /// 完整媒体路径。
    pub path: MediaPath,
    /// 媒体类别。
    pub media_type: MediaType,
    /// 内容子类型，例如 `png` 或 `vnd+json`。
    pub subtype: Option<String>,
    /// 字节数。
    pub size_bytes: u64,
    /// 创建时间（Unix 毫秒）。
    pub created_at_ms: u64,
    /// 最近更新时间（Unix 毫秒）。
    pub updated_at_ms: u64,
}

/// 列表过滤条件；未给出的字段表示不过滤。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MediaFilter {
    /// 只看某一类别。
    pub media_type: Option<MediaType>,
    /// 只看某一子类型（精确匹配）。
    pub subtype: Option<String>,
    /// 创建时间不早于此值。
    pub created_after_ms: Option<u64>,
    /// 创建时间不晚于此值。
    pub created_before_ms: Option<u64>,
    /// 字节数下限。
    pub min_size_bytes: Option<u64>,
    /// 字节数上限。
    pub max_size_bytes: Option<u64>,
    /// 结果条数上限。
    pub limit: Option<usize>,
}

/// 更新媒体的参数；未给出的字段表示不修改。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MediaUpdate {
    /// 替换后的字节；`None` 表示不替换内容。
    pub bytes: Option<Vec<u8>>,
    /// 替换后的子类型；`None` 表示不修改子类型。
    pub subtype: Option<String>,
}

/// 磁盘空间策略。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaSpaceControl {
    /// 媒体类别。
    pub media_type: MediaType,
    /// 子类型；`None` 表示该类别下全部子类型。
    pub subtype: Option<String>,
    /// 最多保留的条目数。
    pub max_entries: Option<u64>,
    /// 最多占用的字节数。
    pub max_bytes: Option<u64>,
    /// 最长保留时间；超过后移除。
    pub max_age: Option<Duration>,
}

/// 内存缓存策略。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaCacheControl {
    /// 媒体类别。
    pub media_type: MediaType,
    /// 子类型；`None` 表示该类别下全部子类型。
    pub subtype: Option<String>,
    /// 最多缓存的条目数。
    pub max_entries: Option<u64>,
    /// 最多缓存的字节数。
    pub max_bytes: Option<u64>,
}

/// 媒体操作的错误。
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MediaError {
    /// 会话 ID 不是 UUID 形状。
    #[error("invalid session id")]
    InvalidSessionId,
    /// 媒体类别未知。
    #[error("invalid media type: {0}")]
    InvalidType(String),
    /// 路径不是 `session-media://<sid>/<type>/<id>` 形状。
    #[error("invalid media path: {0}")]
    InvalidPath(String),
    /// 媒体 ID 为空、超长或含非法字符。
    #[error("invalid media id: {0}")]
    InvalidId(String),
    /// 子类型超长或含非法字符。
    #[error("invalid media subtype: {0}")]
    InvalidSubtype(String),
    /// 媒体文件名不符合 `subtype-uuid` 形状。
    #[error("corrupted media filename: {0}")]
    Corrupted(String),
    /// 会话目录、媒体文件或索引项不存在。
    #[error("media not found")]
    NotFound,
    /// 只读缓存的接口未命中。
    #[error("media is not cached")]
    CacheMiss,
    /// 请求被策略拒绝。
    #[error("media request rejected: {0}")]
    Rejected(String),
    /// 读写、创建目录或索引持久化失败。
    #[error("media storage failure: {0}")]
    Io(String),
}
