//! Linux 登录会话的 Secret Service，凭据通过标准输入交付。

use super::{CredentialError, MAX_MODEL_CREDENTIAL_BYTES, SecretBlob, SystemBackend, VaultBackend};
use std::{io, process::Command, time::Duration};
use zeroize::Zeroizing;

const SECRET_TOOL: &str = "/usr/bin/secret-tool";
const HELPER_TIMEOUT: Duration = Duration::from_secs(5);

mod helper;

impl VaultBackend for SystemBackend {
    fn read_secret(&self, target: &str) -> Result<Option<SecretBlob>, CredentialError> {
        let mut command = Command::new(SECRET_TOOL);
        command.args(["lookup", "codeagent-slot", target]);
        let output =
            helper::run(command, None, HELPER_TIMEOUT).map_err(CredentialError::Platform)?;
        if !output.status.success() {
            return if output.status.code() == Some(1)
                && !output.stderr_present
                && output.stdout.is_empty()
            {
                Ok(None)
            } else {
                Err(helper_failed())
            };
        }
        Ok(Some(decode(&output.stdout)?))
    }

    fn write_secret(&self, target: &str, blob: &mut [u8]) -> Result<(), CredentialError> {
        let mut command = Command::new(SECRET_TOOL);
        command.args(["store", "--label=CodeAgent", "codeagent-slot", target]);
        let encoded = encode(blob);
        let output = helper::run(command, Some(&encoded[..]), HELPER_TIMEOUT)
            .map_err(CredentialError::Platform)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(helper_failed())
        }
    }

    fn delete_secret(&self, target: &str) -> Result<(), CredentialError> {
        let mut command = Command::new(SECRET_TOOL);
        command.args(["clear", "codeagent-slot", target]);
        let output =
            helper::run(command, None, HELPER_TIMEOUT).map_err(CredentialError::Platform)?;
        if output.status.success() || (output.status.code() == Some(1) && !output.stderr_present) {
            Ok(())
        } else {
            Err(helper_failed())
        }
    }
}

fn encode(blob: &[u8]) -> SecretBlob {
    let digits = b"0123456789abcdef";
    let mut encoded = Zeroizing::new(vec![0; blob.len() * 2]);
    for (pair, byte) in encoded
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(blob.iter().copied())
    {
        pair[0] = digits[(byte >> 4) as usize];
        pair[1] = digits[(byte & 15) as usize];
    }
    encoded
}

fn decode(bytes: &[u8]) -> Result<SecretBlob, CredentialError> {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if bytes.is_empty()
        || !bytes.len().is_multiple_of(2)
        || bytes.len() > MAX_MODEL_CREDENTIAL_BYTES * 2
    {
        return Err(CredentialError::InvalidCredential);
    }
    let nibble = |digit: u8| match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        _ => Err(CredentialError::InvalidCredential),
    };
    let mut blob = SecretBlob::new(vec![0; bytes.len() / 2]);
    for (pair, byte) in bytes.as_chunks::<2>().0.iter().zip(blob.iter_mut()) {
        *byte = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Ok(blob)
}

fn helper_failed() -> CredentialError {
    CredentialError::Platform(io::Error::other("Secret Service operation failed"))
}

#[cfg(test)]
#[path = "../tests/unit/linux/tests.rs"]
mod tests;
