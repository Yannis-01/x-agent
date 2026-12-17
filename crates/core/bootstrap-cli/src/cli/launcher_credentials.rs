//! 进程内系统凭据写入和短期设备令牌轮换。

use core_bootstrap_runtime::{
    LocalService,
    device_credentials::{CredentialError, DeviceCredentials, MAX_TOKEN_TTL, TokenScope},
};
use std::{io, net::SocketAddr};

pub(super) struct LauncherCredentials {
    credentials: DeviceCredentials,
    address: SocketAddr,
    device_id: String,
    purpose: Purpose,
}

#[derive(Clone, Copy)]
enum Purpose {
    Device,
    Approval,
    Plugin,
    Profile,
    BrowserBootstrap,
}

impl LauncherCredentials {
    /// 设备绑定取自启动器实际持有的服务及监听套接字。
    /// 只读维护模式沿用管理员凭据。
    pub(super) fn from_service(service: &LocalService) -> io::Result<Option<Self>> {
        Self::from_service_scope(service, Purpose::Device)
    }

    pub(super) fn approval_operator(service: &LocalService) -> io::Result<Option<Self>> {
        Self::from_service_scope(service, Purpose::Approval)
    }

    pub(super) fn plugin_operator(service: &LocalService) -> io::Result<Option<Self>> {
        Self::from_service_scope(service, Purpose::Plugin)
    }

    pub(super) fn profile_operator(service: &LocalService) -> io::Result<Option<Self>> {
        Self::from_service_scope(service, Purpose::Profile)
    }

    pub(super) fn browser_bootstrap(service: &LocalService) -> io::Result<Option<Self>> {
        Self::from_service_scope(service, Purpose::BrowserBootstrap)
    }

    fn from_service_scope(service: &LocalService, purpose: Purpose) -> io::Result<Option<Self>> {
        let Some(credentials) = service.device_credentials() else {
            return Ok(None);
        };
        let address = service.local_addr()?;
        let reference = match purpose {
            Purpose::Device => agent_local_credentials::system_device_reference(address),
            Purpose::Approval => agent_local_credentials::approval_device_reference(address),
            Purpose::Plugin => agent_local_credentials::plugin_device_reference(address),
            Purpose::Profile => agent_local_credentials::profile_device_reference(address),
            Purpose::BrowserBootstrap => {
                agent_local_credentials::browser_bootstrap_device_reference(address)
            }
        }
        .map_err(io::Error::other)?;
        let device_kind = match purpose {
            Purpose::Device if cfg!(windows) => "windows-local-client",
            Purpose::Device => "local-client",
            Purpose::Approval => "local-approval-operator",
            Purpose::Plugin => "local-plugin-operator",
            Purpose::Profile => "local-profile-operator",
            Purpose::BrowserBootstrap => "local-browser-bootstrap",
        };
        let device_id = format!("{device_kind}:{address}");
        Self::register(credentials, address, device_id, reference, purpose)
    }

    /// A resident device keeps its revocation identity across ephemeral port changes.
    pub(super) fn resident(service: &LocalService, id: &str) -> io::Result<Option<Self>> {
        let Some(credentials) = service.device_credentials() else {
            return Ok(None);
        };
        Self::register(
            credentials,
            service.local_addr()?,
            format!("resident:{id}"),
            format!("resident://{id}"),
            Purpose::Device,
        )
    }

    fn register(
        credentials: DeviceCredentials,
        address: SocketAddr,
        device_id: String,
        reference: String,
        purpose: Purpose,
    ) -> io::Result<Option<Self>> {
        if let Err(error) = credentials.register_device(&device_id, "local-user", &reference) {
            // 已明确撤销的本机绑定不重新发布。绑定不匹配或持久化失败仍阻止启动。
            if matches!(error, CredentialError::DeviceUnavailable)
                && credentials
                    .device_binding_revoked(&device_id, "local-user", &reference)
                    .map_err(io::Error::other)?
            {
                return Ok(None);
            }
            return Err(io::Error::other(error));
        }
        Ok(Some(Self {
            credentials,
            address,
            device_id,
            purpose,
        }))
    }

    pub(super) fn issue(
        &self,
        publish: impl FnOnce(SocketAddr, &str, i64) -> io::Result<()>,
    ) -> io::Result<()> {
        let scopes: &[TokenScope] = match self.purpose {
            Purpose::Device => &[TokenScope::Read, TokenScope::Write],
            Purpose::Approval => &[TokenScope::Approve],
            Purpose::Plugin => &[TokenScope::PluginManage],
            Purpose::Profile => &[TokenScope::ProfileManage],
            // Read/Write 用于校验给浏览器的委托，HTTP 层只允许该令牌签发连接码。
            Purpose::BrowserBootstrap => {
                &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write]
            }
        };
        let token = self
            .credentials
            .issue_token(&self.device_id, scopes, MAX_TOKEN_TTL)
            .map_err(io::Error::other)?;
        // 若系统凭据写入失败，只撤销本次签发的令牌，现有连接可继续使用旧令牌至到期。
        if publish(self.address, token.expose_secret(), token.expires_at).is_err() {
            self.credentials
                .revoke_token(&token.token_id)
                .map_err(io::Error::other)?;
            return Err(io::Error::other(
                "could not publish local client credential",
            ));
        }
        Ok(())
    }

    pub(super) fn device_id(&self) -> &str {
        &self.device_id
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    pub(super) fn publish_initial(&self) -> io::Result<()> {
        self.issue(|address, token, expiry| match self.purpose {
            Purpose::Device => publish(address, token, expiry),
            Purpose::Approval => {
                agent_local_credentials::save_approval_token(address, token, expiry)
                    .map_err(io::Error::other)
            }
            Purpose::Plugin => agent_local_credentials::save_plugin_token(address, token, expiry)
                .map_err(io::Error::other),
            Purpose::Profile => agent_local_credentials::save_profile_token(address, token, expiry)
                .map_err(io::Error::other),
            Purpose::BrowserBootstrap => {
                agent_local_credentials::save_browser_bootstrap_token(address, token, expiry)
                    .map_err(io::Error::other)
            }
        })
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn publish(address: SocketAddr, secret: &str, expires_at: i64) -> io::Result<()> {
    agent_local_credentials::save_device_token(address, secret, expires_at)
        .map_err(io::Error::other)
}

#[cfg(test)]
#[path = "../../tests/unit/cli/launcher_credentials/tests.rs"]
mod tests;
