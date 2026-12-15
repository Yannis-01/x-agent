//! 串行确认和进程内 ZIP 下载登记。审计成功后才分发下载句柄。

use super::{Command, Principal, problem, snapshot::Snapshot};
use axum::{
    body::Bytes,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use codeagent_plugin_runtime_diagnostics::archive;
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 16;
const MAX_DOWNLOADS: usize = 2;

#[derive(Clone)]
pub(super) struct Registry {
    entries: Arc<Mutex<HashMap<[u8; 32], Entry>>>,
    downloads: Arc<Semaphore>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            downloads: Arc::new(Semaphore::new(MAX_DOWNLOADS)),
        }
    }
}

struct Entry {
    principal: Principal,
    command: [u8; 32],
    token: Zeroizing<[u8; 32]>,
    expires_at: Instant,
    expires_at_unix_seconds: u64,
    published: Option<Publication>,
}

struct Publication {
    id: String,
    bytes: Bytes,
    sha256: String,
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

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Receipt<'a> {
    ConfirmationRequired {
        confirmation_token: String,
        expires_at_unix_seconds: u64,
    },
    Ready {
        export_id: &'a str,
        download_path: String,
        sha256: &'a str,
        size_bytes: usize,
        expires_at_unix_seconds: u64,
    },
}

impl Entry {
    fn receipt(&self) -> serde_json::Result<serde_json::Value> {
        let receipt = match &self.published {
            Some(publication) => Receipt::Ready {
                export_id: &publication.id,
                download_path: format!("/api/v1/diagnostics/exports/{}", publication.id),
                sha256: &publication.sha256,
                size_bytes: publication.bytes.len(),
                expires_at_unix_seconds: self.expires_at_unix_seconds,
            },
            None => Receipt::ConfirmationRequired {
                confirmation_token: hex::encode(self.token.as_ref()),
                expires_at_unix_seconds: self.expires_at_unix_seconds,
            },
        };
        serde_json::to_value(receipt)
    }

    fn verify(&self, token: String, command: [u8; 32]) -> Result<(), Error> {
        let token = Zeroizing::new(token);
        let mut decoded = Zeroizing::new([0; 32]);
        if token.len() != 64
            || hex::decode_to_slice(token.as_bytes(), &mut *decoded).is_err()
            || self.command != command
            || !bool::from(self.token.ct_eq(&*decoded))
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl Registry {
    pub(super) fn export(
        &self,
        principal: Principal,
        input: Command,
        store: &SqliteStore,
        capture: impl FnOnce() -> Result<Snapshot, StorageError>,
    ) -> Result<serde_json::Value, Error> {
        let mut entries = self.entries.try_lock().map_err(|_| Error::Unavailable)?;
        let now = Instant::now();
        entries.retain(|_, entry| entry.expires_at > now);
        let (namespace, device_digest) = match &principal {
            Principal::Launcher => (&b"launcher"[..], None),
            Principal::Device(device) => (&device[..], Some(device)),
        };
        let key = digest(
            b"codeagent.diagnostic-export.key.v1",
            &[namespace, input.idempotency_key.as_bytes()],
        );
        let command = digest(
            b"codeagent.diagnostic-export.command.v1",
            &[&key, input.request_id.as_bytes()],
        );
        if let Some(token) = input.confirmation_token {
            let entry = entries.get_mut(&key).ok_or(Error::Conflict)?;
            entry.verify(token, command)?;
            if entry.published.is_none() {
                let bytes = archive::build(capture()?).map_err(|_| Error::Unavailable)?;
                let checksum = <[u8; 32]>::from(Sha256::digest(&bytes));
                let publication = Publication {
                    id: hex::encode(random()?),
                    bytes: Bytes::from(bytes),
                    sha256: hex::encode(checksum),
                };
                let lifetime = deadline()?;
                store.record_diagnostic_export(&key, &command, &checksum, device_digest, || {
                    entry.expires_at > Instant::now()
                })?;
                (entry.expires_at, entry.expires_at_unix_seconds) = lifetime;
                entry.published = Some(publication);
            }
            return entry.receipt().map_err(|_| Error::Unavailable);
        }
        if let Some(entry) = entries.get(&key) {
            if entry.command != command || entry.published.is_some() {
                return Err(Error::Conflict);
            }
            return entry.receipt().map_err(|_| Error::Unavailable);
        }
        if entries.len() >= MAX_ENTRIES {
            return Err(Error::Unavailable);
        }
        if store.has_diagnostic_export(&key)? {
            return Err(Error::Conflict);
        }
        let (expires_at, expires_at_unix_seconds) = deadline()?;
        let entry = Entry {
            principal,
            command,
            token: Zeroizing::new(random()?),
            expires_at,
            expires_at_unix_seconds,
            published: None,
        };
        let response = entry.receipt().map_err(|_| Error::Unavailable)?;
        entries.insert(key, entry);
        Ok(response)
    }

    pub(super) fn download(&self, principal: Principal, id: &str) -> Result<Bytes, Error> {
        let mut entries = self.entries.try_lock().map_err(|_| Error::Unavailable)?;
        entries.retain(|_, entry| entry.expires_at > Instant::now());
        let bytes = entries
            .values()
            .filter(|entry| entry.principal == principal)
            .filter_map(|entry| entry.published.as_ref())
            .find(|entry| entry.id == id)
            .ok_or(Error::NotFound)?
            .bytes
            .clone();
        // 底层网络释放最终切片后再归还并发配额。
        let permit = self
            .downloads
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Unavailable)?;
        Ok(Bytes::from_owner(Download {
            bytes,
            _permit: permit,
        }))
    }
}

pub(super) fn digest(domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    for value in parts {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value);
    }
    hasher.finalize().into()
}

fn random() -> Result<[u8; 32], Error> {
    let mut value = [0; 32];
    getrandom::fill(&mut value).map_err(|_| Error::Unavailable)?;
    Ok(value)
}

fn deadline() -> Result<(Instant, u64), Error> {
    let expiry = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Unavailable)?;
    Ok((
        Instant::now() + TTL,
        expiry.as_secs().saturating_add(TTL.as_secs()),
    ))
}

pub(super) enum Error {
    Conflict,
    NotFound,
    Unavailable,
}

impl From<StorageError> for Error {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Conflict(_) | StorageError::DuplicateIdempotency => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Conflict => problem(
                StatusCode::CONFLICT,
                "conflict",
                "diagnostic confirmation or command conflicts",
            ),
            Self::NotFound => problem(
                StatusCode::NOT_FOUND,
                "not_found",
                "diagnostic download not found",
            ),
            Self::Unavailable => problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "diagnostic export unavailable",
            ),
        }
    }
}
