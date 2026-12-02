//! One authenticated snapshot is the sole durable commit point.

use core_contracts::platform_login::{
    LoginError, LoginScope, LoginSecret, LoginSession, PlatformLoginStorageKey,
};
use core_services::PlatformAccountSnapshot;
use ring::aead::{AES_256_GCM, Aad, BoundKey, Nonce, NonceSequence, OpeningKey, SealingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

const FILE_NAME: &str = "platform-login.v1.sealed";
const MAX_FILE: usize = 4 * 1024 * 1024;
pub(super) const MAX_SCOPES: usize = 128;
const FORMAT: &[u8; 8] = b"CALOGv1\0";
const NONCE_LEN: usize = 12;

/// The random operation identifier also reconciles uncertain replacement errors.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Index {
    pub operation: [u8; 16],
    pub scopes: BTreeMap<LoginScope, ScopeEntry>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScopeEntry {
    pub epoch: u64,
    pub login_version: u64,
    pub credential_version: u64,
    pub session: Option<StoredSession>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredSession {
    pub snapshot: LoginSession,
    #[serde(
        serialize_with = "serialize_secret",
        deserialize_with = "deserialize_secret"
    )]
    pub credential: LoginSecret,
}

fn serialize_secret<S: serde::Serializer>(
    secret: &LoginSecret,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(secret.expose())
}

fn deserialize_secret<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<LoginSecret, D::Error> {
    LoginSecret::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

impl Index {
    pub fn public_snapshot(
        &self,
        include: impl Fn(&LoginSession) -> bool,
    ) -> PlatformAccountSnapshot {
        self.scopes
            .iter()
            .filter_map(|(scope, entry)| {
                entry
                    .session
                    .as_ref()
                    .filter(|session| include(&session.snapshot))
                    .map(|s| (scope.clone(), s.snapshot.clone()))
            })
            .collect()
    }
}

pub(super) struct Store {
    path: PathBuf,
    key_id: String,
    key: Mutex<Option<Arc<PlatformLoginStorageKey>>>,
}

impl Store {
    pub(super) fn open(
        directory: &Path,
        key: Option<Arc<PlatformLoginStorageKey>>,
    ) -> Result<(Self, Index), LoginError> {
        let directory = fs::canonicalize(directory).map_err(|_| LoginError::Storage)?;
        let mut hash = Sha256::new();
        hash.update(b"CodeAgent/platform login key/v1\0");
        hash.update(directory.as_os_str().as_encoded_bytes());
        let hash = hash.finalize();
        let key_id = hex::encode(hash.get(..16).ok_or(LoginError::Storage)?);
        let store = Self {
            path: directory.join(FILE_NAME),
            key_id,
            key: Mutex::new(key),
        };
        let index = store.read()?.unwrap_or_default();
        Ok((store, index))
    }

    fn key(&self, create: bool) -> Result<Arc<PlatformLoginStorageKey>, LoginError> {
        let mut guard = self.key.lock().map_err(|_| LoginError::Storage)?;
        if let Some(key) = guard.as_ref() {
            return Ok(key.clone());
        }
        let key = match agent_local_credentials::load_service_key(&self.key_id)
            .map_err(|_| LoginError::Storage)?
        {
            Some(key) => key,
            None if create => {
                let mut key = Zeroizing::new([0; 32]);
                getrandom::fill(&mut *key).map_err(|_| LoginError::Storage)?;
                agent_local_credentials::save_service_key(&self.key_id, &key)
                    .map_err(|_| LoginError::Storage)?;
                key
            }
            None => return Err(LoginError::Storage),
        };
        let key = Arc::new(PlatformLoginStorageKey::new(*key).map_err(|_| LoginError::Storage)?);
        *guard = Some(key.clone());
        Ok(key)
    }

    fn read(&self) -> Result<Option<Index>, LoginError> {
        let mut bytes = match read_bounded(&self.path) {
            Ok(Some(bytes)) => Zeroizing::new(bytes),
            Ok(None) => return Ok(None),
            Err(_) => return Err(LoginError::Storage),
        };
        if !bytes.starts_with(FORMAT) {
            return Err(LoginError::Storage);
        }
        let payload = bytes.get_mut(FORMAT.len()..).ok_or(LoginError::Storage)?;
        let (nonce, ciphertext) = payload
            .split_first_chunk_mut::<NONCE_LEN>()
            .ok_or(LoginError::Storage)?;
        let key = self.key(false)?;
        let key = ring::aead::UnboundKey::new(&AES_256_GCM, key.expose())
            .map_err(|_| LoginError::Storage)?;
        let mut key = OpeningKey::new(key, OneNonce(Some(*nonce)));
        let plaintext = key
            .open_in_place(Aad::from(self.key_id.as_bytes()), ciphertext)
            .map_err(|_| LoginError::Storage)?;
        let index: Index = serde_json::from_slice(plaintext).map_err(|_| LoginError::Storage)?;
        if index.scopes.len() > MAX_SCOPES {
            return Err(LoginError::Storage);
        }
        Ok(Some(index))
    }

    pub(super) fn commit(&self, index: &Index) -> Result<(), LoginError> {
        let mut serialized =
            Zeroizing::new(serde_json::to_vec(index).map_err(|_| LoginError::Storage)?);
        let limit = MAX_FILE - FORMAT.len() - NONCE_LEN - AES_256_GCM.tag_len();
        if serialized.len() > limit {
            return Err(LoginError::Storage);
        }
        let key = self.key(true)?;
        let nonce = random_bytes::<NONCE_LEN>()?;
        let key = ring::aead::UnboundKey::new(&AES_256_GCM, key.expose())
            .map_err(|_| LoginError::Storage)?;
        let mut key = SealingKey::new(key, OneNonce(Some(nonce)));
        let tag = key
            .seal_in_place_separate_tag(Aad::from(self.key_id.as_bytes()), &mut serialized)
            .map_err(|_| LoginError::Storage)?;
        let directory = self.path.parent().ok_or(LoginError::Storage)?;
        let mut file =
            tempfile::NamedTempFile::new_in(directory).map_err(|_| LoginError::Storage)?;
        file.write_all(FORMAT)
            .and_then(|()| file.write_all(&nonce))
            .and_then(|()| file.write_all(&serialized))
            .and_then(|()| file.write_all(tag.as_ref()))
            .and_then(|()| file.as_file().sync_all())
            .map_err(|_| LoginError::Storage)?;
        if file.persist(&self.path).is_ok() && sync_directory(directory).is_ok() {
            return Ok(());
        }
        // If replacement took effect, keep the in-memory view aligned with the
        // authenticated index. A different operation ID is a failed commit.
        match self.read()? {
            Some(actual) if actual.operation == index.operation => Ok(()),
            _ => Err(LoginError::Storage),
        }
    }
}

struct OneNonce(Option<[u8; NONCE_LEN]>);

impl NonceSequence for OneNonce {
    fn advance(&mut self) -> Result<Nonce, ring::error::Unspecified> {
        self.0
            .take()
            .map(Nonce::assume_unique_for_key)
            .ok_or(ring::error::Unspecified)
    }
}

pub(super) fn random_bytes<const SIZE: usize>() -> Result<[u8; SIZE], LoginError> {
    let mut bytes = [0; SIZE];
    getrandom::fill(&mut bytes).map_err(|_| LoginError::Storage)?;
    Ok(bytes)
}

fn read_bounded(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let limit = u64::try_from(MAX_FILE).map_err(io::Error::other)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    let mut contents = Vec::new();
    let size = usize::try_from(metadata.len()).map_err(io::Error::other)?;
    contents.try_reserve_exact(size).map_err(io::Error::other)?;
    File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut contents)?;
    if contents.len() > MAX_FILE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(contents))
}

fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return File::open(directory)?.sync_all();
    #[cfg(not(unix))]
    {
        // The staged file was synchronized before the platform replacement.
        let _ = directory;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/platform_login/store.rs"]
mod tests;
