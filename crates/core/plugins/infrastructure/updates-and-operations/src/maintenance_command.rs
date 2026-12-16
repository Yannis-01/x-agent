//! 人工维护命令的身份校验与确认阶段判定。

use sha2::{Digest, Sha256};

pub enum CommandIntent {
    Preview,
    Confirm { digest: String },
}

#[derive(Debug, PartialEq, Eq)]
pub enum CommandRejection {
    InvalidIdentity,
    InvalidToken,
}

pub fn classify(
    request_id: &str,
    idempotency_key: &str,
    token: Option<&str>,
) -> Result<CommandIntent, CommandRejection> {
    if !valid_identity(request_id) || !valid_identity(idempotency_key) {
        return Err(CommandRejection::InvalidIdentity);
    }
    let Some(token) = token else {
        return Ok(CommandIntent::Preview);
    };
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CommandRejection::InvalidToken);
    }
    Ok(CommandIntent::Confirm {
        digest: hex::encode(Sha256::digest(token)),
    })
}

fn valid_identity(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}
