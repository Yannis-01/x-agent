//! 已安装插件清单的 Cordis 适配器与只读数据源。

//! 安装库与信任根由宿主在启动时确定；插件只接收装配好的数据源，不读取组合根状态。

use crate::{
    InstallationError, InstalledPluginList, PluginInstallationStore, TrustedKeyRing,
    open_local_plugin_store,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
use std::{convert::Infallible, io, path::Path, sync::Arc};

/// 宿主打开的已安装插件只读清单。
#[derive(Clone)]
pub struct PluginInventorySource {
    store: Arc<PluginInstallationStore>,
    trust: Arc<TrustedKeyRing>,
}

impl PluginInventorySource {
    /// 在数据目录下打开安装库，并用当前信任根重验已发布版本。
    pub fn open(data_dir: &Path, trust: TrustedKeyRing) -> io::Result<Self> {
        Ok(Self {
            store: Arc::new(open_local_plugin_store(data_dir)?),
            trust: Arc::new(trust),
        })
    }

    pub(crate) fn list_verified(&self) -> Result<InstalledPluginList, InstallationError> {
        self.store.list_verified(&self.trust)
    }
}

/// 当前代次的清单句柄；未配置信任根时没有可读取的安装库。
#[derive(Clone)]
pub struct PluginInventoryService {
    source: Option<PluginInventorySource>,
}

impl Service for PluginInventoryService {
    const NAME: &'static str = "codeagent.plugin-inventory";
}

impl PluginInventoryService {
    pub(crate) fn new(source: Option<PluginInventorySource>) -> Self {
        Self { source }
    }

    pub(crate) fn source(&self) -> Option<&PluginInventorySource> {
        self.source.as_ref()
    }
}

/// 发布清单服务，并在 HTTP 服务可用时登记已安装插件清单路由。
pub struct PluginInventoryPlugin;

impl Plugin for PluginInventoryPlugin {
    type Config = Option<PluginInventorySource>;
    type Input = Option<PluginInventorySource>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PluginInventoryService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let service = PluginInventoryService::new(input.clone());
        ctx.provide(Arc::new(service.clone()))
            .map_err(io::Error::other)?;
        // HTTP 服务缺席时只发布清单服务；登记失败则阻止本次激活。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx).map_err(io::Error::other)?;
            crate::http::register(&ctx, &registrar, service)?;
        }
        Ok(())
    }
}
