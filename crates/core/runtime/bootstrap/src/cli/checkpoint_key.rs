//! 受信任启动器从系统凭据库读取持久密钥后注入服务进程。

use codeagent_plugin_agent_runtime::agent_loop::CheckpointSealKey;
use std::{env, io};

const VARIABLE: &str = "CODEAGENT_CHECKPOINT_SEAL_KEY";

pub(super) fn from_launcher() -> io::Result<Option<CheckpointSealKey>> {
    match env::var(VARIABLE) {
        Ok(secret) => decode(&secret).map(Some),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(invalid_key()),
    }
}

fn decode(value: &str) -> io::Result<CheckpointSealKey> {
    let mut key = [0; 32];
    hex::decode_to_slice(value, &mut key).map_err(|_| invalid_key())?;
    if key == [0; 32] {
        return Err(invalid_key());
    }
    Ok(CheckpointSealKey::new(key))
}

fn invalid_key() -> io::Error {
    // 所有解析错误均使用固定消息，避免凭据进入日志、回执或状态文件。
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid checkpoint signing credential",
    )
}

#[cfg(test)]
#[path = "../../tests/unit/bin/codeagent-server/checkpoint_key/tests.rs"]
mod tests;
