//! Session media download boundary. The host supplies resolved paths and the
//! read permission check; the transport owns URI validation and safe file opening.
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
use std::{
    future::Future,
    fs::File,
    io,
    path::{Path as FsPath, PathBuf},
};
use tokio::io::AsyncReadExt;

/// Runtime-owned media lookup and session directory resolution.
pub trait MediaDownloadHost: Clone + Send + Sync + 'static {
    fn media_path(
        &self,
        session: &SessionId,
        uri: &str,
    ) -> impl Future<Output = Option<PathBuf>> + Send;

    fn session_data_dir(&self, session: &SessionId) -> Option<PathBuf>;
}

/// Runtime-owned read permission check for a session and request headers.
pub trait MediaReadAccess: Clone + Send + Sync + 'static {
    fn can_read(&self, headers: &HeaderMap, session: &str) -> bool;
}

pub async fn download<S, A>(
    State(state): State<S>,
    Extension(access): Extension<A>,
    Path((sid, kind, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode>
where
    S: MediaDownloadHost,
    A: MediaReadAccess,
{
    let missing = StatusCode::NOT_FOUND;
    let uri = format!("session-media://{sid}/{kind}/{id}");
    let session = SessionId::from(sid.clone());
    let parsed = parse_media_uri(&session, &uri).map_err(|_| missing)?;
    if parsed.session_id != session || parsed.path.0 != uri {
        return Err(missing);
    }
    let file = state.media_path(&session, &uri).await.ok_or(missing)?;
    let directory = {
        let state = state.clone();
        let access = access.clone();
        let headers = headers.clone();
        let sid = sid.clone();
        tokio::task::spawn_blocking(move || {
            if !access.can_read(&headers, &sid) {
                return None;
            }
            state.session_data_dir(&SessionId::from(sid))
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(missing)?
    };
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

// The session media layout is projects/<project>/<sid>/media/<type>/<id>.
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

#[cfg(test)]
#[path = "../tests/unit/media.rs"]
mod tests;
