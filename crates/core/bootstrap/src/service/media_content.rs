//! 按会话媒体引用下载内容，禁止将客户端路径直接交给文件系统。
use super::LocalAccess;
use crate::ServerState;
use axum::{
    Extension,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_session_management::codeagent::session_media::path::{
    media_type_name, parse_media_uri,
};
use core_contracts::SessionId;
use std::{fs::File, io, path::Path as FsPath};
use tokio::io::AsyncReadExt;

pub(super) async fn download(
    State(state): State<ServerState>,
    Extension(access): Extension<LocalAccess>,
    Path((sid, kind, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let missing = StatusCode::NOT_FOUND;
    let uri = format!("session-media://{sid}/{kind}/{id}");
    let session = SessionId::from(sid.clone());
    let parsed = parse_media_uri(&session, &uri).map_err(|_| missing)?;
    if parsed.session_id != session || parsed.path.0 != uri {
        return Err(missing);
    }
    let media = state.session_media().ok_or(missing)?;
    let sessions = state.session_service().ok_or(missing)?;
    let directory = {
        let sid = sid.clone();
        let headers = headers.clone();
        let access = access.clone();
        let session = session.clone();
        tokio::task::spawn_blocking(move || {
            if !access.can_read(&headers, &sid) {
                return None;
            }
            sessions.api.get_session_data_dir(&session).ok()
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(missing)?
    };
    let file = media
        .api
        .get_media_absolute_path(&session, &uri)
        .await
        .map_err(|_| missing)?;
    let opened = tokio::task::spawn_blocking(move || {
        let expected = std::path::absolute(&directory)?
            .join("media")
            .join(media_type_name(parsed.media_type))
            .join(&parsed.id);
        if file != expected {
            return Err(io::ErrorKind::NotFound.into());
        }
        open_media(&file)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| missing)?;
    let size = opened.metadata().map_err(|_| missing)?.len();
    let stream = authorized_chunks(opened, size, move || access.can_read(&headers, &sid));
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_DISPOSITION, "attachment".to_owned()),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

// A slow reader must neither retain a whole attachment nor hold a permission snapshot.
fn authorized_chunks(
    opened: File,
    size: u64,
    can_read: impl Fn() -> bool + Send + 'static,
) -> impl futures_util::Stream<Item = io::Result<Vec<u8>>> + Send + 'static {
    let file = tokio::fs::File::from_std(opened).take(size);
    futures_util::stream::try_unfold((file, can_read), |(mut file, can_read)| async move {
        if file.limit() == 0 {
            return Ok::<_, io::Error>(None);
        }
        let mut bytes = vec![0; 64 * 1024];
        let count = file.read(&mut bytes).await?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let can_read = tokio::task::spawn_blocking(move || can_read().then_some(can_read))
            .await
            .map_err(io::Error::other)?
            .ok_or(io::ErrorKind::PermissionDenied)?;
        bytes.truncate(count);
        Ok(Some((bytes, (file, can_read))))
    })
}

// 目录层次由 SessionMedia 固定为 projects/<project>/<sid>/media/<type>/<id>。
fn open_media(path: &FsPath) -> io::Result<File> {
    let root = path.ancestors().nth(6).ok_or(io::ErrorKind::InvalidInput)?;
    let relative = path.strip_prefix(root).map_err(io::Error::other)?;
    if !relative
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    open_child(root, relative)
}

#[cfg(unix)]
fn open_child(root: &FsPath, relative: &FsPath) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::unix::fs::MetadataExt;
    let mut dir = File::open(root)?;
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        if parts.peek().is_some() {
            flags |= OFlags::DIRECTORY;
        }
        dir = openat(&dir, part, flags, Mode::empty())?.into();
    }
    let meta = dir.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

#[cfg(windows)]
fn open_child(root: &FsPath, relative: &FsPath) -> io::Result<File> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle,
    };
    // 在打开后续组件前保留父目录句柄并禁止重命名。
    let mut parents = Vec::new();
    let mut current = root.to_owned();
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(&current)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file 在调用期间存活，info 指向独占可写的结构体。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if parts.peek().is_none() {
            if !file.metadata()?.is_file() || info.nNumberOfLinks != 1 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            return Ok(file);
        }
        parents.push(file);
    }
    Err(io::ErrorKind::InvalidInput.into())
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
