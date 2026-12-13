//! Environment keys consumed by this component. All reads are scoped to its identity.
use environment_management_contracts::Field;
use std::{env::VarError, io};
use zeroize::Zeroizing;

const BEARER: &str = "CODEAGENT_BEARER_TOKEN";
const CHECKPOINT: &str = "CODEAGENT_CHECKPOINT_SEAL_KEY";

environment_management_contracts::declare!(
    "local-credentials",
    Field::new(BEARER).sensitive(),
    Field::new(CHECKPOINT).sensitive(),
);

pub(super) fn bearer() -> Result<String, VarError> {
    ENVIRONMENT.var(BEARER)
}

/// 手工启动的服务只接受启动器传入的令牌，不回退到客户端凭据库。
pub fn launcher_bearer() -> io::Result<Zeroizing<String>> {
    bearer().map(Zeroizing::new).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "CODEAGENT_BEARER_TOKEN is required",
        )
    })
}

/// 启动器传入的检查点签名密钥。格式校验由持有检查点类型的调用方完成。
pub fn launcher_checkpoint_key() -> Result<Option<Zeroizing<String>>, crate::CredentialError> {
    match ENVIRONMENT.var(CHECKPOINT) {
        Ok(value) => Ok(Some(Zeroizing::new(value))),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(crate::CredentialError::InvalidCredential),
    }
}
