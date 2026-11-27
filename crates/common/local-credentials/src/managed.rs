//! 用户服务的稳定根密钥只存在于系统凭据库。

use super::{BLOB_BYTES, Backend, CredentialError, StoredBlob, SystemBackend};
use zeroize::Zeroizing;

pub(super) const PREFIX: &str = "CodeAgent/Service/StartupKey/v1/";
const TAG: &[u8; 8] = b"CAKEYv1\0";

pub fn load_service_key(id: &str) -> Result<Option<Zeroizing<[u8; 32]>>, CredentialError> {
    load(&SystemBackend, id)
}

pub fn save_service_key(id: &str, key: &[u8; 32]) -> Result<(), CredentialError> {
    save(&SystemBackend, id, key)
}

fn target(id: &str) -> Result<String, CredentialError> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(CredentialError::InvalidCredential);
    }
    Ok(format!("{PREFIX}{id}"))
}

fn load(store: &impl Backend, id: &str) -> Result<Option<Zeroizing<[u8; 32]>>, CredentialError> {
    let Some(blob) = store.read(&target(id)?)? else {
        return Ok(None);
    };
    let mut key = Zeroizing::new([0_u8; 32]);
    key.copy_from_slice(&blob[8..40]);
    if &blob[..8] != TAG
        || blob[40..].iter().any(|byte| *byte != 0)
        || key.iter().all(|byte| *byte == 0)
    {
        return Err(CredentialError::InvalidCredential);
    }
    Ok(Some(key))
}

fn save(store: &impl Backend, id: &str, key: &[u8; 32]) -> Result<(), CredentialError> {
    let target = target(id)?;
    if key.iter().all(|byte| *byte == 0) {
        return Err(CredentialError::InvalidCredential);
    }
    let mut blob = StoredBlob::new([0; BLOB_BYTES]);
    blob[..8].copy_from_slice(TAG);
    blob[8..40].copy_from_slice(key);
    store.write(&target, &mut blob)
}

#[cfg(test)]
#[path = "../tests/unit/managed/tests.rs"]
mod tests;
