//! 由回环模型接入读取启动器提供的可选凭据。
use crate::{LoopbackModelProvider, ProviderConfigError};
use environment_management_contracts::Field;
use std::{env::VarError, io, net::SocketAddr};

const TOKEN: &str = "CODEAGENT_MODEL_TOKEN";

environment_management_contracts::declare!(crate::PLUGIN_ID, Field::new(TOKEN).sensitive());

impl LoopbackModelProvider {
    /// 手动启动时才允许从环境注入固定令牌。托管服务使用显式的凭据解析器。
    pub fn from_launcher(address: SocketAddr, model: impl Into<String>) -> io::Result<Self> {
        let credential = match ENVIRONMENT.var(TOKEN) {
            Ok(value) => Some(value),
            Err(VarError::NotPresent) => None,
            Err(VarError::NotUnicode(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    ProviderConfigError::InvalidCredential,
                ));
            }
        };
        Self::new(address, model, credential.as_deref()).map_err(io::Error::other)
    }
}
