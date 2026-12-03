//! 确认令牌与过程内下载登记。已发布 ZIP 和令牌不落盘。

use super::{Request, archive};
use axum::body::Bytes;
use context_management_contracts::{
    SessionExportAudit, SessionExportError, SessionExportQuery, SessionExportStore,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "../../tests/unit/session_export/registry/tests.rs"]
mod tests;

const MAX_CONTENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_ZIP_BYTES: usize = 20 * 1024 * 1024;
const MAX_CACHED_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 32;
const MAX_DOWNLOADS: usize = 4;
const TTL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(crate) struct SessionExports {
    root: PathBuf,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    downloads: Arc<Semaphore>,
}

struct Entry {
    owner: String,
    session: String,
    command: String,
    expires: Instant,
    expires_at_unix_seconds: u64,
    token: Zeroizing<[u8; 32]>,
    view: [u8; 32],
    publication: Option<Publication>,
}

struct Publication {
    id: String,
    path: String,
    bytes: Bytes,
}

struct Download {
    bytes: Bytes,
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Download {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl SessionExports {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            entries: Arc::default(),
            downloads: Arc::new(Semaphore::new(MAX_DOWNLOADS)),
        }
    }

    pub(super) fn apply(
        &self,
        store: &dyn SessionExportStore,
        session: &str,
        owner: &str,
        input: Request,
    ) -> Result<Value, SessionExportError> {
        // 压包和发布串行化，并在忙时拒绝新增工作，避免阻塞任务和内存排队。
        let mut entries = self
            .entries
            .try_lock()
            .map_err(|_| SessionExportError::Unavailable)?;
        let now = Instant::now();
        entries.retain(|_, item| item.expires > now);
        let version = input.state_version.to_string();
        let key = fingerprint(&[owner, session, &input.idempotency_key]);
        let command = fingerprint(&[&key, &input.request_id, &version]);
        let query = SessionExportQuery {
            session,
            owner,
            version: input.state_version,
            maximum: MAX_CONTENT_BYTES,
        };
        if let Some(received) = input.confirmation_token {
            store.authorize_export(session, owner)?;
            let cached_bytes: usize = entries
                .values()
                .filter_map(|entry| entry.publication.as_ref())
                .map(|publication| publication.bytes.len())
                .sum();
            let entry = entries.get_mut(&key).ok_or(SessionExportError::Conflict)?;
            let received = Zeroizing::new(received);
            let mut received_bytes = Zeroizing::new([0_u8; 32]);
            if received.len() != 64
                || hex::decode_to_slice(received.as_bytes(), &mut *received_bytes).is_err()
                || !bool::from(entry.token.ct_eq(&*received_bytes))
                || entry.command != command
            {
                return Err(SessionExportError::Conflict);
            }
            if let Some(publication) = &entry.publication {
                return Ok(ready(entry, publication, input.state_version));
            }
            let snapshot = store.read_export(query)?;
            if snapshot.session != session || snapshot.owner != owner {
                return Err(SessionExportError::NotFound);
            }
            if snapshot.version != input.state_version || snapshot.digest != entry.view {
                return Err(SessionExportError::Conflict);
            }
            let bytes = archive::build(&self.root, snapshot)?;
            if bytes.len() > MAX_ZIP_BYTES {
                return Err(SessionExportError::Conflict);
            }
            if cached_bytes + bytes.len() > MAX_CACHED_BYTES {
                return Err(SessionExportError::Unavailable);
            }
            let id = hex::encode(random()?);
            let path = format!(
                "/api/v1/sessions/{}/exports/{id}",
                encode_path_segment(session)
            );
            let (expires, expiry) = deadline()?;
            if entry.expires <= Instant::now() {
                return Err(SessionExportError::Conflict);
            }
            let zip_digest = format!("{:x}", Sha256::digest(&bytes));
            let receipt = store.commit_export(SessionExportAudit {
                session,
                owner,
                version: input.state_version,
                maximum: MAX_CONTENT_BYTES,
                key_digest: &key,
                command_digest: &command,
                view_digest: &entry.view,
                zip_digest: &zip_digest,
            })?;
            // 先确认可信存储已提交同一主体、键和内容，再让下载登记对外可见。
            if receipt.session != session
                || receipt.owner != owner
                || receipt.key_digest != key
                || receipt.zip_digest != zip_digest
            {
                return Err(SessionExportError::Unavailable);
            }
            let publication = Publication {
                id,
                path,
                bytes: Bytes::from(bytes),
            };
            entry.expires = expires;
            entry.expires_at_unix_seconds = expiry;
            let response = ready(entry, &publication, input.state_version);
            entry.publication = Some(publication);
            return Ok(response);
        }

        if let Some(entry) = entries.get(&key) {
            store.authorize_export(session, owner)?;
            if entry.command != command || entry.publication.is_some() {
                return Err(SessionExportError::Conflict);
            }
            return Ok(preview(entry, input.state_version));
        }
        if entries.len() >= MAX_ENTRIES {
            return Err(SessionExportError::Unavailable);
        }
        let view = store.begin_export(query, &key)?;
        let (expires, expires_at_unix_seconds) = deadline()?;
        let entry = Entry {
            owner: owner.into(),
            session: session.into(),
            command,
            expires,
            expires_at_unix_seconds,
            token: Zeroizing::new(random()?),
            view,
            publication: None,
        };
        let response = preview(&entry, input.state_version);
        entries.insert(key, entry);
        Ok(response)
    }

    pub(super) fn download(
        &self,
        session: &str,
        owner: &str,
        id: &str,
    ) -> Result<Bytes, SessionExportError> {
        let mut entries = self
            .entries
            .try_lock()
            .map_err(|_| SessionExportError::Unavailable)?;
        let now = Instant::now();
        entries.retain(|_, item| item.expires > now);
        let bytes = entries
            .values()
            .filter(|entry| entry.owner == owner && entry.session == session)
            .filter_map(|entry| entry.publication.as_ref())
            .find(|publication| publication.id == id)
            .map(|publication| publication.bytes.clone())
            .ok_or(SessionExportError::NotFound)?;
        // 网络背压可能使响应在句柄过期后仍持有缓冲区，到最后一个切片释放时才归还名额。
        let permit = Arc::clone(&self.downloads)
            .try_acquire_owned()
            .map_err(|_| SessionExportError::Unavailable)?;
        Ok(Bytes::from_owner(Download {
            bytes,
            _permit: permit,
        }))
    }
}

fn preview(entry: &Entry, version: i64) -> Value {
    json!({
        "state": "confirmation_required", "session_id": entry.session, "state_version": version,
        "confirmation_token": hex::encode(entry.token.as_ref()),
        "expires_at_unix_seconds": entry.expires_at_unix_seconds,
    })
}

fn ready(entry: &Entry, publication: &Publication, version: i64) -> Value {
    json!({
        "state": "ready", "session_id": entry.session, "state_version": version, "export_id": publication.id,
        "download_path": publication.path, "size_bytes": publication.bytes.len(),
        "expires_at_unix_seconds": entry.expires_at_unix_seconds,
    })
}

fn deadline() -> Result<(Instant, u64), SessionExportError> {
    let utc = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SessionExportError::Unavailable)?
        + TTL;
    Ok((Instant::now() + TTL, utc.as_secs()))
}

fn random() -> Result<[u8; 32], SessionExportError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| SessionExportError::Unavailable)?;
    Ok(bytes)
}

fn fingerprint(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn encode_path_segment(segment: &str) -> String {
    // 即使历史 Session 标识符包含斜杠，也只占用一个 URL 路径组件。
    let mut path = String::new();
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'~')
            || (byte == b'.' && !matches!(segment, "." | ".."))
        {
            path.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(path, "%{byte:02X}");
        }
    }
    path
}
