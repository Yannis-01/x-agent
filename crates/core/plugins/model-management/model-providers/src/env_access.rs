//! 由回环模型接入读取启动器提供的可选凭据。
use crate::{LoopbackModelProvider, ProviderConfigError};
use environment_management_contracts::Field;
use std::{io, net::SocketAddr};

const TOKEN: &str = "CODEAGENT_MODEL_TOKEN";

environment_management_contracts::declare!(crate::PLUGIN_ID, Field::new(TOKEN).sensitive());

impl LoopbackModelProvider {
    /// 手动启动时才允许从环境注入固定令牌。托管服务使用显式的凭据解析器。
    pub fn from_launcher(
        address: SocketAddr,
        model: impl Into<String>,
        managed_service: bool,
    ) -> io::Result<Self> {
        if managed_service {
            return Self::new(address, model, None).map_err(io::Error::other);
        }
        let credential = ENVIRONMENT
            .read(TOKEN)?
            .map(|value| {
                value.into_string().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        ProviderConfigError::InvalidCredential,
                    )
                })
            })
            .transpose()?;
        Self::new(address, model, credential.as_deref()).map_err(io::Error::other)
    }
}
