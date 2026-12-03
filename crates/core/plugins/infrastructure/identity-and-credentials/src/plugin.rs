use identity_and_credentials_contracts::identity::{
    CredentialStoreError, NewDeviceToken, StoredDevicePrincipal,
};
// 可信设备身份及浏览器引导以同一个 Cordis 代次发布。

use super::{CredentialManager, DeviceCredentials};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use identity_and_credentials_contracts::services::{
    AuthenticatedUserProfilePublisher, AuthenticatedUserProfileService,
    DeviceCredentialStoreService,
};
use std::{convert::Infallible, fs::File, io, sync::Arc};

pub mod login_cli;
mod login_provider;
mod platform_login;
mod platform_login_binding;
mod platform_login_events;
mod platform_login_workflow;

pub use login_provider::{LoginProviderPlugin, LoginProviderPluginConfig, LoginProviderService};
pub use platform_login::{
    LoginProviderLease, PlatformLoginControl, PlatformLoginExtension, PlatformLoginPlugin,
    PlatformLoginPluginConfig,
};
pub use platform_login_events::{PlatformLoginCommandBinding, PlatformLoginCommandClient};

pub struct DeviceCredentialsPlugin;

impl Plugin for DeviceCredentialsPlugin {
    type Config = Arc<File>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        DeviceCredentials::NAME
    }

    fn prepare(&self, lock: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(lock)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<DeviceCredentialStoreService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        lock: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let storage = ctx
            .service_snapshot::<DeviceCredentialStoreService>()
            .map_err(io::Error::other)?;
        let mut credentials =
            CredentialManager::new(ArcStore(storage.clone())).map_err(io::Error::other)?;
        credentials.generation = Some(ctx.cancellation());
        credentials._instance_lock = Some(lock.clone());
        let notices = credentials.revocations.clone();
        ctx.defer("effect", move || async move {
            // 已连接的客户端立即复验授权，退出旧代次时不等待定期检查。
            notices.send_replace(());
            Ok::<(), Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(DeviceCredentials::from_backend(credentials)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

struct ArcStore(Arc<DeviceCredentialStoreService>);
impl identity_and_credentials_contracts::identity::DeviceCredentialStore for ArcStore {
    fn device_binding_revoked(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
    ) -> Result<bool, CredentialStoreError> {
        self.0
            .device_binding_revoked(device_id, owner_id, keychain_reference)
    }
    fn register_device_identity(
        &self,
        device_id: &str,
        owner_id: &str,
        keychain_reference: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.0
            .register_device_identity(device_id, owner_id, keychain_reference, now)
    }
    fn insert_device_token(&self, token: NewDeviceToken<'_>) -> Result<bool, CredentialStoreError> {
        self.0.insert_device_token(token)
    }
    fn find_active_device_token(
        &self,
        token_hash: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<Option<StoredDevicePrincipal>, CredentialStoreError> {
        self.0
            .find_active_device_token(token_hash, instance_epoch, now)
    }
    fn revoke_device_token(
        &self,
        token_id: &str,
        instance_epoch: &str,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.0.revoke_device_token(token_id, instance_epoch, now)
    }
    fn revoke_owned_device_identity(
        &self,
        device_id: &str,
        owner_id: Option<&str>,
        now: i64,
    ) -> Result<bool, CredentialStoreError> {
        self.0
            .revoke_owned_device_identity(device_id, owner_id, now)
    }
}

mod factory;
pub use factory::{Activation, Factory};

/// 发布由宿主已完成认证的用户资料快照。
pub struct PublishAuthenticatedUserProfilePlugin;

impl Plugin for PublishAuthenticatedUserProfilePlugin {
    type Config = Arc<AuthenticatedUserProfilePublisher>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        AuthenticatedUserProfileService::NAME
    }

    fn prepare(&self, profile: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(profile)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        profile: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(profile.service()).map_err(io::Error::other)?;
        Ok(())
    }
}
