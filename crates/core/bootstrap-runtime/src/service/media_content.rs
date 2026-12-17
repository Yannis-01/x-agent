//! 按会话媒体引用投影大输出；下载边界由 transport 的 `MediaDownloadHost` 实现。
use crate::ServerState;
use codeagent_plugin_session_management::codeagent::session_media::path::parse_media_uri;
use core_bootstrap_transport::media::MediaDownloadHost;
use core_contracts::SessionId;
use std::future::Future;
use std::path::{Path as FsPath, PathBuf};

impl MediaDownloadHost for ServerState {
    fn media_path(
        &self,
        session: &SessionId,
        uri: &str,
    ) -> impl Future<Output = Option<PathBuf>> + Send {
        async move {
            let media = self.session_media()?;
            media
                .api
                .get_media_absolute_path(session, uri)
                .await
                .ok()
        }
    }

    fn session_data_dir(&self, session: &SessionId) -> Option<PathBuf> {
        self.session_service()?
            .api
            .get_session_data_dir(session)
            .ok()
    }
}

use base64::{Engine as _, engine::general_purpose::STANDARD};
use codeagent_plugin_sdk_integration::sse_event_bus::StreamLimits;
use codeagent_plugin_session_management::codeagent::session_media::SessionMediaWriter;
use context_management_contracts::session::session_media::MediaType;
use serde_json::Value;

/// 在进入 journal 前投影一次。会话原文和模型上下文不经过这个转换。
///
/// 新记录的载荷是领域信封的业务载荷（snake_case 领域字段）；迁移前的旧记录和
/// 仍有 wire 写入方的记录（内核投影、session 映射）保持 wire 字段。两种形态都
/// 在这里外置大输出，其余格式转换在读侧完成。
pub(super) fn project(
    writer: &SessionMediaWriter,
    sid: &str,
    event: &str,
    payload: &mut Value,
    limits: StreamLimits,
) {
    // 领域信封记录：工具进度的 output/full_output，工具结束的 result 输出。
    if event == "agent-runtime/loop.tool_call_progress" {
        let session = SessionId::from(sid.to_owned());
        let threshold = limits.artifact_inline_threshold_bytes;
        for field in ["output", "full_output"] {
            if let Some(value) = payload.get_mut(field) {
                store_text(writer, &session, value, threshold);
            }
        }
        return;
    }
    if event == "agent-runtime/loop.tool_call_completed" {
        let session = SessionId::from(sid.to_owned());
        let threshold = limits.artifact_inline_threshold_bytes;
        for pointer in ["/result/Completed/content", "/result/Failed/detail"] {
            if let Some(value) = payload.pointer_mut(pointer) {
                store_text(writer, &session, value, threshold);
            }
        }
        return;
    }
    let progress = event == "session.next.tool.progress";
    if !progress && event != "message.part.updated" {
        return;
    }
    let session = SessionId::from(sid.to_owned());
    let threshold = limits.artifact_inline_threshold_bytes;
    if progress {
        for field in ["output", "fullOutput"] {
            if let Some(value) = payload.get_mut(field) {
                store_text(writer, &session, value, threshold);
            }
        }
        return;
    }
    let Some(part) = payload.get_mut("part") else {
        return;
    };
    if part.get("type").and_then(Value::as_str) == Some("file") {
        store_file(writer, &session, part, threshold);
        return;
    }
    if part.get("type").and_then(Value::as_str) != Some("tool") {
        return;
    }
    let Some(state) = part.get_mut("state") else {
        return;
    };
    for field in ["output", "error"] {
        if let Some(text) = state.get_mut(field) {
            store_text(writer, &session, text, threshold);
        }
    }
    if state
        .get("attachments")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        return;
    }
    // 预留外层事件与游标空间。小附件合计超限时也要外置。
    let total = serde_json::to_vec(&payload).map_or(usize::MAX, |bytes| bytes.len());
    let threshold = if total.saturating_add(2048) >= limits.max_frame_bytes {
        0
    } else {
        threshold
    };
    if let Some(attachments) = payload
        .pointer_mut("/part/state/attachments")
        .and_then(Value::as_array_mut)
    {
        for file in attachments {
            store_file(writer, &session, file, threshold);
        }
    }
}

fn store_text(writer: &SessionMediaWriter, session: &SessionId, value: &mut Value, limit: usize) {
    let Some(text) = value.as_str().filter(|s| s.len() >= limit) else {
        return;
    };
    let reference = writer.store(session, MediaType::Plain, Some("txt"), text.as_bytes());
    *value =
        Value::String(reference.map_or_else(|_| "[output unavailable]".to_owned(), |uri| uri.0));
}

fn store_file(writer: &SessionMediaWriter, session: &SessionId, file: &mut Value, limit: usize) {
    let Some(url) = file.get_mut("url") else {
        return;
    };
    let Some(raw) = url.as_str() else { return };
    if raw.starts_with("session-media://") {
        if parse_media_uri(session, raw).is_err() {
            *url = Value::String(String::new());
        }
        return;
    }
    let Some(data) = raw.strip_prefix("data:") else {
        if raw.starts_with("file:") || FsPath::new(raw).is_absolute() {
            *url = Value::String(String::new());
        }
        return;
    };
    let reference = data.split_once(',').and_then(|(header, body)| {
        let mime = header.strip_suffix(";base64")?;
        let (family, subtype) = mime.split_once('/')?;
        let kind = match family {
            "image" => MediaType::Image,
            "audio" => MediaType::Audio,
            "video" => MediaType::Video,
            _ => MediaType::Application,
        };
        let bytes = STANDARD.decode(body).ok()?;
        if bytes.len() < limit {
            return Some(None);
        }
        writer
            .store(session, kind, Some(subtype), &bytes)
            .ok()
            .map(|path| Some(path.0))
    });
    match reference {
        Some(None) => {}
        Some(Some(path)) => *url = Value::String(path),
        None => *url = Value::String(String::new()),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/media_content.rs"]
mod tests;
