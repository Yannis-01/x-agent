//! Credential storage compatible with the TypeScript SDK's secure directory.

#[cfg(windows)]
mod windows;

use aes_gcm::{
    AesGcm, Nonce, Tag,
    aead::{AeadInPlace, KeyInit, consts::U16},
    aes::Aes256,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::RngCore;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SALT: &str = "mapper/config.txt";
const COMPONENT_A: &str = "icons/base.svg";
const COMPONENT_B: &str = "mock-tools/get-message.js";
const CIPHERTEXT: &str = "images/config-base.png";
const FILES: &[&str] = &[
    CIPHERTEXT,
    SALT,
    COMPONENT_A,
    COMPONENT_B,
    "request-utils/base.js",
];

type Cipher = AesGcm<Aes256, U16>;
type Entries = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoErrorType {
    EncryptFailed,
    DecryptFailed,
    InvalidFormat,
    KeyMissing,
    StorageError,
    PlatformUnsupported,
}
impl CryptoErrorType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EncryptFailed => "ENCRYPT_FAILED",
            Self::DecryptFailed => "DECRYPT_FAILED",
            Self::InvalidFormat => "INVALID_FORMAT",
            Self::KeyMissing => "KEY_MISSING",
            Self::StorageError => "STORAGE_ERROR",
            Self::PlatformUnsupported => "PLATFORM_UNSUPPORTED",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("Credential is empty")]
    EncryptEmpty,
    #[error("Encrypted ID cannot be empty")]
    DecryptEmpty,
    #[error("Encrypted ID cannot be empty")]
    StorageEmpty,
    #[error("Credential ID or key material is missing")]
    Missing,
    #[error("Invalid credential data")]
    Format,
    #[error("Credential encryption failed")]
    EncryptFailed,
    #[error("Credential decryption failed")]
    DecryptFailed,
    #[error("Credential storage failed")]
    Io(#[from] io::Error),
    #[error("Credential storage task failed")]
    Task(#[from] tokio::task::JoinError),
}

impl CryptoError {
    pub fn error_type(&self) -> CryptoErrorType {
        match self {
            Self::EncryptEmpty | Self::EncryptFailed => CryptoErrorType::EncryptFailed,
            Self::DecryptEmpty | Self::DecryptFailed => CryptoErrorType::DecryptFailed,
            Self::StorageEmpty | Self::Io(_) | Self::Task(_) => CryptoErrorType::StorageError,
            Self::Format => CryptoErrorType::InvalidFormat,
            Self::Missing => CryptoErrorType::KeyMissing,
        }
    }
}

/// Encrypts a credential, returning an error if protection fails.
pub async fn encrypt(text: impl Into<String>) -> Result<String, CryptoError> {
    let text = text.into();
    if text.is_empty() {
        return Err(CryptoError::EncryptEmpty);
    }
    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            if let Ok(encrypted) = windows::protect(&text) {
                return Ok(encrypted);
            }
            common_encrypt(&text)
        }
        #[cfg(not(windows))]
        common_encrypt(&text)
    })
    .await?
}

/// Decrypts a credential protected by DPAPI or the fallback store.
pub async fn decrypt(encrypted_id: impl Into<String>) -> Result<String, CryptoError> {
    let id = encrypted_id.into();
    if id.is_empty() {
        return Err(CryptoError::DecryptEmpty);
    }
    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            if let Ok(decrypted) = windows::unprotect(&id) {
                return Ok(decrypted);
            }
            common_decrypt(&id)
        }
        #[cfg(not(windows))]
        common_decrypt(&id)
    })
    .await?
}

pub async fn clean(encrypted_id: impl Into<String>) -> Result<(), CryptoError> {
    let id = encrypted_id.into();
    if id.is_empty() {
        return Err(CryptoError::StorageEmpty);
    }
    tokio::task::spawn_blocking(move || with_store(false, |root| remove_entries(root, &id))).await?
}

pub async fn exists(encrypted_id: impl Into<String>) -> Result<bool, CryptoError> {
    let id = encrypted_id.into();
    if id.is_empty() {
        return Ok(false);
    }
    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        if windows::unprotect(&id).is_ok() {
            return Ok(true);
        }
        with_store(false, |root| {
            #[cfg(not(windows))]
            return Ok(read_entries(root, CIPHERTEXT)?.contains_key(&id));

            #[cfg(windows)]
            Ok(match decrypt_entries(root, &id) {
                Ok(_) => true,
                Err(CryptoError::Missing | CryptoError::Format | CryptoError::DecryptFailed) => {
                    false
                }
                Err(error) => return Err(error),
            })
        })
    })
    .await?
}

fn store_root() -> Result<PathBuf, CryptoError> {
    let config = env::var_os("CODEAGENT3_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".cac"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "CodeAgent config directory"))?;
    Ok(config.join("secure"))
}

fn with_store<T>(
    create: bool,
    action: impl FnOnce(&Path) -> Result<T, CryptoError>,
) -> Result<T, CryptoError> {
    let root = store_root()?;
    if create {
        fs::create_dir_all(&root)?;
    } else if !root.try_exists()? {
        return action(&root);
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".rust-sdk.lock"))?;
    lock.lock()?;
    action(&root)
}

fn read_entries(root: &Path, file: &str) -> Result<Entries, CryptoError> {
    match fs::read(root.join(file)) {
        Ok(bytes) => {
            let json = STANDARD.decode(bytes).map_err(|_| CryptoError::Format)?;
            serde_json::from_slice(&json).map_err(|_| CryptoError::Format)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Entries::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_entries(root: &Path, file: &str, entries: &Entries) -> Result<(), CryptoError> {
    let path = root.join(file);
    let parent = path.parent().expect("credential shard has a parent");
    fs::create_dir_all(parent)?;
    let json = serde_json::to_vec(entries).map_err(|_| CryptoError::Format)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(STANDARD.encode(json).as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn remove_entries(root: &Path, id: &str) -> Result<(), CryptoError> {
    for file in FILES {
        let mut entries = read_entries(root, file)?;
        if entries.remove(id).is_some() {
            write_entries(root, file, &entries)?;
        }
    }
    Ok(())
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    rand::rng().fill_bytes(&mut bytes);
    bytes
}

fn credential_id() -> String {
    let mut bytes = random::<16>();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn cipher(salt: &[u8], a: &[u8], b: &[u8]) -> Result<Cipher, CryptoError> {
    if salt.len() != 16 || a.len() != 32 || b.len() != 16 {
        return Err(CryptoError::Format);
    }
    let mut combined = [0; 32];
    combined.copy_from_slice(a);
    for (left, right) in combined.iter_mut().zip(b) {
        *left ^= right;
    }
    let mut key = [0; 32];
    let params = scrypt::Params::new(14, 1, 8, key.len()).map_err(|_| CryptoError::Format)?;
    scrypt::scrypt(&combined, salt, &params, &mut key).map_err(|_| CryptoError::Format)?;
    Ok(Cipher::new((&key).into()))
}

fn encrypt_data(cipher: &Cipher, text: &str) -> Result<String, CryptoError> {
    let nonce = Nonce::<U16>::from(random::<16>());
    let mut data = text.as_bytes().to_vec();
    let tag = cipher
        .encrypt_in_place_detached(&nonce, b"", &mut data)
        .map_err(|_| CryptoError::EncryptFailed)?;
    Ok(format!(
        "{}:{}:{}",
        hex::encode(nonce),
        hex::encode(tag),
        hex::encode(data)
    ))
}

fn decrypt_data(cipher: &Cipher, encoded: &str) -> Result<String, CryptoError> {
    let mut parts = encoded.split(':');
    let (Some(nonce), Some(tag), Some(data), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(CryptoError::Format);
    };
    let mut iv = [0; 16];
    let mut auth = [0; 16];
    hex::decode_to_slice(nonce, &mut iv).map_err(|_| CryptoError::Format)?;
    hex::decode_to_slice(tag, &mut auth).map_err(|_| CryptoError::Format)?;
    let mut data = hex::decode(data).map_err(|_| CryptoError::Format)?;
    cipher
        .decrypt_in_place_detached(&Nonce::from(iv), b"", &mut data, &Tag::from(auth))
        .map_err(|_| CryptoError::DecryptFailed)?;
    String::from_utf8(data).map_err(|_| CryptoError::Format)
}

fn common_encrypt(text: &str) -> Result<String, CryptoError> {
    let id = credential_id();
    let salt = random::<16>();
    let a = random::<32>();
    let b = random::<16>();
    let encrypted = encrypt_data(&cipher(&salt, &a, &b)?, text)?;
    with_store(true, |root| {
        let mut written = Vec::new();
        for (file, value) in [
            (SALT, STANDARD.encode(salt)),
            (COMPONENT_A, STANDARD.encode(a)),
            (COMPONENT_B, STANDARD.encode(b)),
            (CIPHERTEXT, encrypted),
        ] {
            let result = read_entries(root, file).and_then(|mut entries| {
                entries.insert(id.clone(), value);
                write_entries(root, file, &entries)
            });
            if let Err(error) = result {
                for file in written {
                    let _ = read_entries(root, file).and_then(|mut entries| {
                        entries.remove(&id);
                        write_entries(root, file, &entries)
                    });
                }
                return Err(error);
            }
            written.push(file);
        }
        Ok(id)
    })
}

fn common_decrypt(id: &str) -> Result<String, CryptoError> {
    with_store(false, |root| decrypt_entries(root, id))
}

fn decrypt_entries(root: &Path, id: &str) -> Result<String, CryptoError> {
    let shard = |file| {
        let entry = read_entries(root, file)?
            .remove(id)
            .ok_or(CryptoError::Missing)?;
        STANDARD.decode(entry).map_err(|_| CryptoError::Format)
    };
    let mut entries = read_entries(root, CIPHERTEXT)?;
    let encrypted = entries.get(id).ok_or(CryptoError::Missing)?;
    let salt = shard(SALT)?;
    let a = shard(COMPONENT_A)?;
    let b = shard(COMPONENT_B)?;
    match decrypt_data(&cipher(&salt, &a, &b)?, encrypted) {
        // The legacy TS retry uses the same parameters as the primary attempt.
        Err(CryptoError::DecryptFailed) => {
            let legacy = cipher(&salt, &a, &b)?;
            let value = decrypt_data(&legacy, encrypted)?;
            entries.insert(id.to_owned(), encrypt_data(&legacy, &value)?);
            write_entries(root, CIPHERTEXT, &entries)?;
            Ok(value)
        }
        result => result,
    }
}
