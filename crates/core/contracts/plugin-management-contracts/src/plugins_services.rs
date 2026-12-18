//! 插件管理的 Cordis Service 槽。
//!
//! 槽里只有查询、安装、卸载、启停和市场的登记。清单的解析规则、安装记录与
//! 市场注册表的读写、缓存目录的维护和组件目录的接入都留在 plugin-management
//! 插件内部。
//!
//! 操作是异步的：启用状态保存在设置文件里，要经过配置服务读写。

use crate::PluginExtensionService;
use crate::plugins::{
    AddMarketplaceRequest, AddedMarketplace, EnabledReport, InstallReport, InstallRequest,
    InstalledPlugin, MarketplaceDetail, MarketplacePlugin, MarketplaceSummary, PluginDetail,
    PluginError, PluginListFilter, PluginScope, RemoveReport, RemoveRequest, RemovedMarketplace,
    SetEnabledRequest,
};
use cordis_rs::Service;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

/// 后端端口里的一次操作。
pub type PluginFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, PluginError>> + Send + 'a>>;

/// 插件管理的后端端口。HTTP 边界只经过这里，不直接读写记录文件。
pub trait PluginManagementBackend: Send + Sync + 'static {
    /// 登记扩展 sidecar 发布的扩展服务。扩展 sidecar 晚于插件管理挂载，主动调用
    /// 这条路径，插件管理只用缓存的已启用实例对齐扩展，不重复登记其他组件。
    ///
    /// 默认实现返回 [`PluginError::Unsupported`]：不提供插件扩展的后端无需实现。
    fn register_extension_service<'a>(
        &'a self,
        service: Arc<PluginExtensionService>,
    ) -> PluginFuture<'a, ()> {
        drop(service);
        Box::pin(async move {
            Err(PluginError::Unsupported(
                "plugin extension registration is not supported".to_owned(),
            ))
        })
    }
    /// 列出在 `directory` 这个项目目录里可见、并且符合 `filter` 的插件。
    fn list<'a>(
        &'a self,
        directory: Option<&'a Path>,
        filter: &'a PluginListFilter,
    ) -> PluginFuture<'a, Vec<InstalledPlugin>>;
    /// 查看一个插件的详情。`scope` 没有给出时，取优先级最高的那一份安装。
    fn detail<'a>(
        &'a self,
        plugin_id: &'a str,
        scope: Option<PluginScope>,
        directory: Option<&'a Path>,
    ) -> PluginFuture<'a, PluginDetail>;
    /// 安装一个插件；它在同一个范围里已经有安装时，更新到请求的版本。
    fn install<'a>(&'a self, request: &'a InstallRequest) -> PluginFuture<'a, InstallReport>;
    /// 卸载一个插件在一个范围里的安装。
    fn remove<'a>(&'a self, request: &'a RemoveRequest) -> PluginFuture<'a, RemoveReport>;
    /// 启用或者禁用一个插件。
    fn set_enabled<'a>(&'a self, request: &'a SetEnabledRequest)
    -> PluginFuture<'a, EnabledReport>;
    /// 全部已登记的市场。
    fn marketplaces(&self) -> PluginFuture<'_, Vec<MarketplaceSummary>>;
    /// 一个市场的详情，包括它提供的插件。
    fn marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, MarketplaceDetail>;
    /// 市场里一个插件的条目。
    fn marketplace_plugin<'a>(
        &'a self,
        marketplace: &'a str,
        plugin: &'a str,
    ) -> PluginFuture<'a, MarketplacePlugin>;
    /// 登记一个市场。
    fn add_marketplace<'a>(
        &'a self,
        request: &'a AddMarketplaceRequest,
    ) -> PluginFuture<'a, AddedMarketplace>;
    /// 移除一个市场，并卸载从它安装的全部插件。
    fn remove_marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, RemovedMarketplace>;
    /// 重新读取一个市场的元数据。
    fn refresh_marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, MarketplaceSummary>;
    /// 设置一个市场是否自动更新。
    fn set_marketplace_auto_update<'a>(
        &'a self,
        name: &'a str,
        auto_update: bool,
    ) -> PluginFuture<'a, ()>;
}

/// 插件管理的 Service 槽，Service 名是 [`PluginManagementService::NAME`]。
#[derive(Clone)]
pub struct PluginManagementService(Arc<dyn PluginManagementBackend>);

impl PluginManagementService {
    /// 用一个后端建立 Service 槽。
    pub fn new(backend: impl PluginManagementBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 登记扩展 sidecar 发布的扩展服务，并用缓存的已启用实例对齐扩展。
    pub async fn register_extension_service(
        &self,
        service: Arc<PluginExtensionService>,
    ) -> Result<(), PluginError> {
        self.0.register_extension_service(service).await
    }

    /// 列出在 `directory` 这个项目目录里可见、并且符合 `filter` 的插件。
    pub async fn list(
        &self,
        directory: Option<&Path>,
        filter: &PluginListFilter,
    ) -> Result<Vec<InstalledPlugin>, PluginError> {
        self.0.list(directory, filter).await
    }

    /// 查看一个插件的详情。`scope` 没有给出时，取优先级最高的那一份安装。
    pub async fn detail(
        &self,
        plugin_id: &str,
        scope: Option<PluginScope>,
        directory: Option<&Path>,
    ) -> Result<PluginDetail, PluginError> {
        self.0.detail(plugin_id, scope, directory).await
    }

    /// 安装一个插件；它在同一个范围里已经有安装时，更新到请求的版本。
    pub async fn install(&self, request: &InstallRequest) -> Result<InstallReport, PluginError> {
        self.0.install(request).await
    }

    /// 卸载一个插件在一个范围里的安装。
    pub async fn remove(&self, request: &RemoveRequest) -> Result<RemoveReport, PluginError> {
        self.0.remove(request).await
    }

    /// 启用或者禁用一个插件。
    pub async fn set_enabled(
        &self,
        request: &SetEnabledRequest,
    ) -> Result<EnabledReport, PluginError> {
        self.0.set_enabled(request).await
    }

    /// 全部已登记的市场。
    pub async fn marketplaces(&self) -> Result<Vec<MarketplaceSummary>, PluginError> {
        self.0.marketplaces().await
    }

    /// 一个市场的详情，包括它提供的插件。
    pub async fn marketplace(&self, name: &str) -> Result<MarketplaceDetail, PluginError> {
        self.0.marketplace(name).await
    }

    /// 市场里一个插件的条目。
    pub async fn marketplace_plugin(
        &self,
        marketplace: &str,
        plugin: &str,
    ) -> Result<MarketplacePlugin, PluginError> {
        self.0.marketplace_plugin(marketplace, plugin).await
    }

    /// 登记一个市场。
    pub async fn add_marketplace(
        &self,
        request: &AddMarketplaceRequest,
    ) -> Result<AddedMarketplace, PluginError> {
        self.0.add_marketplace(request).await
    }

    /// 移除一个市场，并卸载从它安装的全部插件。
    pub async fn remove_marketplace(&self, name: &str) -> Result<RemovedMarketplace, PluginError> {
        self.0.remove_marketplace(name).await
    }

    /// 重新读取一个市场的元数据。
    pub async fn refresh_marketplace(&self, name: &str) -> Result<MarketplaceSummary, PluginError> {
        self.0.refresh_marketplace(name).await
    }

    /// 设置一个市场是否自动更新。
    pub async fn set_marketplace_auto_update(
        &self,
        name: &str,
        auto_update: bool,
    ) -> Result<(), PluginError> {
        self.0.set_marketplace_auto_update(name, auto_update).await
    }
}

impl Service for PluginManagementService {
    const NAME: &'static str = "codeagent.plugin.management";
}
