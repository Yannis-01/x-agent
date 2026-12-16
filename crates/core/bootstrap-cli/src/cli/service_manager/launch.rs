//! 托管启动进程读取系统凭据并为本机服务生成管理员令牌。

use core_bootstrap_runtime::mock_runtime::agent_loop::CheckpointSealKey;
use sha2::{Digest, Sha256};
use std::io;
use zeroize::Zeroizing;

pub(in super::super) struct LaunchSecrets(Zeroizing<[u8; 32]>);

pub(in super::super) fn provision(id: &str) -> io::Result<()> {
    if agent_local_credentials::load_service_key(id)
        .map_err(io::Error::other)?
        .is_none()
    {
        let key = random_key()?;
        agent_local_credentials::save_service_key(id, &key).map_err(io::Error::other)?;
    }
    Ok(())
}

pub(in super::super) fn load(id: &str) -> io::Result<LaunchSecrets> {
    agent_local_credentials::load_service_key(id)
        .map_err(io::Error::other)?
        .map(LaunchSecrets)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "managed startup credential is missing",
            )
        })
}

impl LaunchSecrets {
    pub(in super::super) fn resident_key(&self) -> Zeroizing<[u8; 32]> {
        let mut hash = Sha256::new();
        hash.update(b"CodeAgent/Resident/Discovery/v1");
        hash.update(&self.0[..]);
        Zeroizing::new(hash.finalize().into())
    }

    pub(in super::super) fn checkpoint_key(&self) -> CheckpointSealKey {
        let mut digest = Sha256::new();
        digest.update(b"CodeAgent/Service/CheckpointSealKey/v1\0");
        digest.update(&self.0[..]);
        CheckpointSealKey::new(digest.finalize().into())
    }

    #[cfg(windows)]
    pub(in super::super) fn stop_name(&self, id: &str) -> String {
        // 事件名由安装根密钥和不同用途标签派生，不能用于签名或 API 认证。
        let mut digest = Sha256::new();
        digest.update(b"CodeAgent/Service/ShutdownEvent/v1\0");
        digest.update(&self.0[..]);
        digest.update(id.as_bytes());
        format!(
            r"Global\CodeAgent.Shutdown.{}",
            hex::encode(digest.finalize())
        )
    }
}

pub(in super::super) fn bearer() -> io::Result<Zeroizing<String>> {
    // 管理员令牌仅被进程使用，客户端从系统凭据库读取单独签发的短期设备令牌。
    random_key().map(|key| Zeroizing::new(hex::encode(&key[..])))
}

fn random_key() -> io::Result<Zeroizing<[u8; 32]>> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut key[..]).map_err(io::Error::other)?;
    Ok(key)
}

#[cfg(test)]
#[path = "../../../tests/unit/cli/service_manager/launch/tests.rs"]
mod tests;
