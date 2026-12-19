//! 引用清单在导出时刻的可用性判定。
//!
//! 判定只使用本机已有的事实，导出过程不发起任何网络请求。附件存储是 `session-media`：媒体
//! 文件在磁盘上，索引项在 `media_entries`，URI 形如 `session-media://<sid>/<type>/<id>`。
//!
//! | 引用标识的形状 | 查询 | `Present` | `Missing` | `Unverified` |
//! |---|---|---|---|---|
//! | `session-media://<sid>/<type>/<id>`，或可补全的 `//<sid>/<type>/<id>` | `SessionMediaApi::get_media` | 媒体文件可读 | 文件已被移除 | 媒体服务未接线或查询失败 |
//! | 纯 SHA-256 十六进制摘要 | `SessionMediaApi::lookup_media_by_digest` | 该会话有登记的媒体仍在 | 该会话没有这份摘要的可用媒体 | 媒体服务未接线或查询失败 |
//! | `http(s)://` 远程地址 | 不查询 | — | — | 恒为未验证：导出不联网，离线无法判定 |
//! | 本机路径、`file://`、块序号或无法识别的标识 | 不查询 | — | — | 恒为未验证：跨机器没有意义 |
//!
//! 判定数据源只有 `session_media`（不查工具产物、不查老附件表、不新增服务）：媒体文件是否可读
//! 由 `get_media` 回答，摘要由会话媒体索引回答。早先注释里提到的 `tool-persist` 不在本仓，这
//! 条外部引用解析依赖已删除。

use std::sync::Arc;

use context_management_contracts::BoxFuture;
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMediaService;

use crate::codeagent::session_media::path::MEDIA_URI_PREFIX;

use super::{ExportReference, ReferenceAvailability};

/// 判定一条引用在导出时刻的可用性。
///
/// 端口只回答「在不在」，不返回引用内容，也不改动媒体索引；实现不得发起网络请求。无法判定
/// （没有查询渠道、查询失败、引用形状不支持）时返回
/// [`ReferenceAvailability::Unverified`]，不返回 `Missing`。
pub trait ReferenceProbe: Send + Sync {
    /// 查询一条引用。
    fn availability<'a>(
        &'a self,
        session_id: &'a SessionId,
        reference: &'a ExportReference,
    ) -> BoxFuture<'a, ReferenceAvailability>;
}

/// 生产实现：经会话媒体服务判定。
pub struct ManagedReferences {
    media: Arc<SessionMediaService>,
}

impl ManagedReferences {
    /// 用会话媒体服务创建判定器。
    pub fn new(media: Arc<SessionMediaService>) -> Self {
        Self { media }
    }
}

impl ReferenceProbe for ManagedReferences {
    fn availability<'a>(
        &'a self,
        session_id: &'a SessionId,
        reference: &'a ExportReference,
    ) -> BoxFuture<'a, ReferenceAvailability> {
        Box::pin(async move {
            match shape(&reference.reference_id) {
                ReferenceShape::Media => self.media_uri(session_id, &reference.reference_id).await,
                ReferenceShape::Digest => self.digest(session_id, &reference.reference_id).await,
                ReferenceShape::Remote | ReferenceShape::LocalOrOpaque => {
                    ReferenceAvailability::Unverified
                }
            }
        })
    }
}

impl ManagedReferences {
    /// 核对一条会话媒体 URI。
    async fn media_uri(&self, session_id: &SessionId, path: &str) -> ReferenceAvailability {
        let uri = media_uri(path);
        match self.media.api.get_media(session_id, &uri).await {
            Ok(_) => ReferenceAvailability::Present,
            Err(context_management_contracts::session::session_media::MediaError::NotFound) => {
                ReferenceAvailability::Missing
            }
            Err(_) => ReferenceAvailability::Unverified,
        }
    }

    /// 按内容摘要核对该会话是否还有这份媒体。
    async fn digest(&self, session_id: &SessionId, digest: &str) -> ReferenceAvailability {
        match self
            .media
            .api
            .lookup_media_by_digest(session_id, digest)
            .await
        {
            Ok(Some(_)) => ReferenceAvailability::Present,
            Ok(None) => ReferenceAvailability::Missing,
            Err(_) => ReferenceAvailability::Unverified,
        }
    }
}

/// 引用标识能落到哪一类查询。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReferenceShape {
    /// 远程地址：导出不联网，离线无法判定。
    Remote,
    /// 会话媒体 URI：按 `get_media` 核对媒体文件。
    Media,
    /// 纯 SHA-256 十六进制摘要：按会话媒体索引查。
    Digest,
    /// 本机路径、`file://`、块序号或无法识别的标识。
    LocalOrOpaque,
}

/// 按标识文本判断可用的查询渠道。
fn shape(reference_id: &str) -> ReferenceShape {
    if reference_id.starts_with("http://") || reference_id.starts_with("https://") {
        ReferenceShape::Remote
    } else if reference_id.starts_with(MEDIA_URI_PREFIX) || reference_id.starts_with("//") {
        ReferenceShape::Media
    } else if is_sha256_hex(reference_id) {
        ReferenceShape::Digest
    } else {
        ReferenceShape::LocalOrOpaque
    }
}

/// 把省略协议头的 `//<sid>/<type>/<id>` 补成完整媒体 URI；已是完整形态时原样返回。
fn media_uri(path: &str) -> String {
    if path.starts_with(MEDIA_URI_PREFIX) {
        path.to_owned()
    } else {
        format!("session-media:{path}")
    }
}

/// 64 位小写或大写十六进制。
fn is_sha256_hex(reference_id: &str) -> bool {
    reference_id.len() == 64_usize && reference_id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_export/reference/tests.rs"]
mod tests;
