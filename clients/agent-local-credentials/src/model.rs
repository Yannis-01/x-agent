//! 模型密钥按不可变版本存入服务账户的系统凭据库。

use super::{CredentialError, SecretBlob, SecretToken, SystemBackend, VaultBackend};
use zeroize::Zeroizing;

pub(super) const PREFIX: &str = "CodeAgent/Service/ModelCredential/v1/";
pub const MAX_MODEL_CREDENTIAL_BYTES: usize = 1024;

pub fn load_model_credential(version: &str) -> Result<Option<SecretToken>, CredentialError> {
    load(&SystemBackend, version)
}

pub fn save_model_credential(version: &str, token: &str) -> Result<(), CredentialError> {
    save(&SystemBackend, version, token)
}

pub fn remove_model_credential(version: &str) -> Result<(), CredentialError> {
    remove(&SystemBackend, version)
}

fn target(version: &str) -> Result<String, CredentialError> {
    if version.len() != 32
        || !version
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(CredentialError::InvalidCredential);
    }
    Ok(format!("{PREFIX}{version}"))
}

fn validate(token: &[u8]) -> Result<(), CredentialError> {
    if token.is_empty()
        || token.len() > MAX_MODEL_CREDENTIAL_BYTES
        || !token.iter().all(u8::is_ascii_graphic)
    {
        return Err(CredentialError::InvalidCredential);
    }
    Ok(())
}

fn load(store: &impl VaultBackend, version: &str) -> Result<Option<SecretToken>, CredentialError> {
    store
        .read_secret(&target(version)?)?
        .map(|blob| {
            validate(&blob)?;
            let token =
                std::str::from_utf8(&blob).map_err(|_| CredentialError::InvalidCredential)?;
            Ok(SecretToken(Zeroizing::new(token.to_owned())))
        })
        .transpose()
}

fn save(store: &impl VaultBackend, version: &str, token: &str) -> Result<(), CredentialError> {
    validate(token.as_bytes())?;
    let target = target(version)?;
    if store.read_secret(&target)?.is_some() {
        // 发布和恢复既有版本时不允许覆盖其他活动 Turn 持有的凭据。
        return Err(CredentialError::InvalidCredential);
    }
    let mut blob = SecretBlob::new(token.as_bytes().to_owned());
    store.write_secret(&target, &mut blob)
}

fn remove(store: &impl VaultBackend, version: &str) -> Result<(), CredentialError> {
    store.delete_secret(&target(version)?)
}

#[cfg(test)]
#[path = "../tests/unit/model/tests.rs"]
mod tests;
