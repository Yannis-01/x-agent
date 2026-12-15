//! Workspace 插件在一个 Cordis 代次中的装配。

use crate::http;
use crate::plugin::listeners;
use crate::repository::Repository;
use crate::workspace::{SessionDirectorySource, WorkspaceService};
use configuration_and_feature_flags_contracts::services::{SettingsProvider, SettingsWriter};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
use std::{io, path::PathBuf, sync::Arc};
use storage_contracts::services::StorageService;

/// 插件配置。
#[derive(Clone)]
pub struct WorkspaceConfig {
    /// 登记库文件；装配方给出数据目录下的绝对路径。
    pub database_path: PathBuf,
    /// 对账使用的会话目录来源；为 `None` 时使用会话服务。
    pub session_directory_source: Option<Arc<dyn SessionDirectorySource>>,
}

/// 发布 Workspace 服务，注册 HTTP 路由与会话事件监听，并在后台完成启动对账。
#[derive(Default)]
pub struct WorkspacePlugin;

impl Plugin for WorkspacePlugin {
    type Config = WorkspaceConfig;
    type Input = WorkspaceConfig;
    type PrepareError = io::Error;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        WorkspaceService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        if config.database_path.as_os_str().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace database path must not be empty",
            ));
        }
        Ok(config)
    }

    /// 会话服务只在装配方没有提供会话目录来源时才需要。
    fn inject(&self, config: &Self::Input) -> InjectSpec {
        let spec = InjectSpec::none()
            .require::<StorageService>()
            .require::<HttpServerService>()
            // 信任状态保存在全局配置文件里，读写都经配置模块。
            .require::<SettingsProvider>()
            .require::<SettingsWriter>();
        if config.session_directory_source.is_some() {
            spec
        } else {
            spec.require::<SessionService>()
        }
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let storage = ctx.get::<StorageService>().map_err(io::Error::other)?;
        let repository = Repository::new(storage, config.database_path.clone());
        // 表结构确认失败时不发布服务；装配方决定是否继续启动其余插件。
        repository.open().await.map_err(io::Error::other)?;
        // 两个服务都持有内部状态的引用，取出拥有所有权的副本后随插件代次存活。
        let provider = ctx
            .get::<SettingsProvider>()
            .map_err(io::Error::other)?
            .call(|provider, _| provider.clone())
            .map_err(io::Error::other)?;
        let writer = ctx
            .get::<SettingsWriter>()
            .map_err(io::Error::other)?
            .call(|writer, _| writer.clone())
            .map_err(io::Error::other)?;
        let trust_store = crate::workspace::TrustStore { provider, writer };
        let service = WorkspaceService::new(repository, ctx.cancellation(), trust_store);
        let state = service.state().clone();

        // 路由与监听都随本代次撤销。
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        http::register(&ctx, &registrar, service.clone())?;
        http::register_find(&ctx, &registrar, service.clone())?;
        listeners::mount(&ctx, state.clone())?;
        ctx.provide(Arc::new(service)).map_err(io::Error::other)?;
        let source: Arc<dyn SessionDirectorySource> = match &config.session_directory_source {
            Some(source) => Arc::clone(source),
            None => {
                let sessions = ctx.get::<SessionService>().map_err(io::Error::other)?;
                Arc::new(crate::plugin::reconcile::SessionServiceDirectory::new(
                    sessions,
                ))
            }
        };
        // 对账在后台执行，不延长挂载；退役时随代次取消。
        ctx.spawn_task(crate::plugin::reconcile::run(state.clone(), source))
            .map_err(io::Error::other)?;
        ctx.defer("close workspace database", move || async move {
            state.repository.close().await.map_err(io::Error::other)
        })
        .map_err(io::Error::other)?;
        Ok(())
    }
}
