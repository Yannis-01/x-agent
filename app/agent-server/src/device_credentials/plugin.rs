//! 可信设备身份及浏览器引导以同一个 Cordis 代次发布。

use super::DeviceCredentials;
use agent_storage_sqlite::SqliteStore;
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, Service};
use std::{convert::Infallible, fs::File, io, sync::Arc};

impl Service for DeviceCredentials {
    const NAME: &'static str = "codeagent.credentials.devices";
}

pub(crate) struct DeviceCredentialsPlugin;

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
        InjectSpec::none().require::<SqliteStore>()
    }

    async fn apply(&self, ctx: ApplyContext, lock: &Self::Input) -> Result<(), Self::ApplyError> {
        let storage = ctx.try_service::<SqliteStore>().map_err(io::Error::other)?;
        let mut credentials =
            DeviceCredentials::new(storage.as_ref().clone()).map_err(io::Error::other)?;
        credentials.generation = Some(ctx.cancellation());
        credentials._instance_lock = Some(lock.clone());
        let notices = credentials.revocations.clone();
        ctx.effect(move || async move {
            // 已连接的客户端立即复验授权，退出旧代次时不等待定期检查。
            notices.send_replace(());
            Ok::<(), Infallible>(())
        })
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(credentials))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
