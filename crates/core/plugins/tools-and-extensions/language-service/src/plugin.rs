//! 语言服务宿主的 Cordis 适配入口。
//!
//! 激活时读取已启用的内置语言服务器插件并建立路由表，登记起始目录，发布
//! `LanguageService`，订阅工具结果里的文件变更，并登记 `lsp.updated` 的公开事件
//! 映射。激活不启动任何进程；服务器在第一次被需要时才启动。

use std::{collections::BTreeMap, convert::Infallible, path::Path, sync::Arc};

use cordis_plugin_sdk::{
    CallbackError, Context, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    ResourceError,
};
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use language_service_contracts::{
    LanguageService, LanguageServiceSlot, LspStatus, LspUpdatedEvent, LspUpdatedProperties,
    ServerDefinition, ServerId,
};
use plugin_management_contracts::{PluginListFilter, PluginManagementService, PluginStatus};
use tool_execution_contracts::services::tool_runtime::{ToolResultEvent, ToolResultNotice};

use crate::host::{Host, KnownServer, Status, StatusSink};
use crate::{LanguageServiceConfig, PLUGIN_ID};

mod event_envelope;
mod factory;
pub use factory::{Activation, Factory};

/// 内置语言服务器的定义表，从 CLI 的 `lsp-plugin-cac.json` 移植。
const BUILTIN_SERVERS: &str = include_str!("../data/builtin-servers.json");

/// 语言服务宿主的 Cordis 组件。
pub struct LanguageServicePlugin;

/// 宿主的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum LanguageServicePluginError {
    #[error("the language service host cannot be assembled: {0}")]
    Assembly(String),
    #[error(transparent)]
    Resource(#[from] cordis_plugin_sdk::ResourceError),
}

impl Plugin for LanguageServicePlugin {
    type Config = LanguageServiceConfig;
    type Input = LanguageServiceConfig;
    type PrepareError = Infallible;
    type ApplyError = LanguageServicePluginError;

    fn name(&self) -> &str {
        PLUGIN_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 插件管理、公开事件映射和工具运行时都是可选依赖：缺席时分别退化为
        // “内置服务器全部未启用”、“不上报状态”和“不同步文件变更”。
        InjectSpec::none()
            .optional::<PluginManagementService>()
            .optional::<PublicEventMappingService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let enabled = enabled_builtin_plugins(&context, &config.directory).await;
        let servers = builtin_servers(&enabled);
        let status = Arc::new(CordisStatusSink {
            context: context.context().clone(),
        });
        let host = Arc::new(Host::new(
            config.launcher.clone(),
            &servers,
            status,
            Default::default(),
        ));
        host.register(config.directory.as_ref()).await;
        context
            .provide(Arc::new(LanguageServiceSlot(host.clone())))
            .map_err(|error| {
                tracing::error!(%error, "the language service cannot be published");
                LanguageServicePluginError::Assembly("the service cannot be published".to_owned())
            })?;
        // 写工具修改文件后，把内容同步给已打开该文件的服务器。
        let syncing = Arc::clone(&host);
        context
            .on(
                Listener::<ToolResultEvent>::observer(move |_, notice: ToolResultNotice| {
                    let host = Arc::clone(&syncing);
                    async move {
                        for edit in notice.result.file_edits() {
                            host.did_change(Path::new(edit.path())).await;
                        }
                        Ok::<(), CallbackError>(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(|error| LanguageServicePluginError::Assembly(error.to_string()))?;
        // 传输适配器在场时登记状态事件的公开投影。
        if let Ok(registry) = context.service_snapshot::<PublicEventMappingService>() {
            registry
                .register(&context, public_events())
                .map_err(|error| LanguageServicePluginError::Assembly(error.to_string()))?;
        }
        // 宿主退役时关闭全部服务器。
        let closing = Arc::clone(&host);
        context
            .defer("language-service-shutdown", move || {
                let host = Arc::clone(&closing);
                async move {
                    host.shutdown().await;
                    Ok::<(), ResourceError>(())
                }
            })
            .map_err(|error| LanguageServicePluginError::Assembly(error.to_string()))?;
        Ok(())
    }
}

/// 内置服务器插件是否启用。插件管理缺席时全部按未启用处理，与内置插件默认
/// 关闭的规则一致。
async fn enabled_builtin_plugins(context: &PluginRunContext, directory: &Path) -> Vec<String> {
    let Ok(service) = context.service_snapshot::<PluginManagementService>() else {
        return Vec::new();
    };
    let filter = PluginListFilter {
        search: None,
        scope: None,
        status: Some(PluginStatus::Enabled),
        builtin: Some(true),
    };
    service
        .list(Some(directory), &filter)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|plugin| plugin.name)
        .collect()
}

/// 已启用的内置插件携带的服务器。
fn builtin_servers(enabled: &[String]) -> Vec<KnownServer> {
    let Ok(document) = serde_json::from_str::<BuiltinDocument>(BUILTIN_SERVERS) else {
        return Vec::new();
    };
    let mut servers = Vec::new();
    for plugin in document.plugins {
        if !enabled.contains(&plugin.name) {
            continue;
        }
        for (server, definition) in plugin.lsp_servers {
            servers.push(KnownServer {
                id: ServerId {
                    plugin: plugin.name.clone(),
                    server: server.clone(),
                },
                definition,
            });
        }
    }
    servers
}

/// 定义表的线格式。
#[derive(serde::Deserialize)]
struct BuiltinDocument {
    plugins: Vec<BuiltinPlugin>,
}

#[derive(serde::Deserialize)]
struct BuiltinPlugin {
    name: String,
    #[serde(rename = "lspServers")]
    lsp_servers: BTreeMap<String, ServerDefinition>,
}

/// 把状态变化发射为进程内的 `lsp.updated`。
struct CordisStatusSink {
    context: Context,
}

impl StatusSink for CordisStatusSink {
    fn status(&self, workspace: &Path, status: Status, error: Option<&str>) {
        let workspace = workspace.to_string_lossy().into_owned();
        let properties = LspUpdatedProperties {
            workspace: workspace.clone(),
            status: match status {
                Status::Initialized => LspStatus::Initialized,
                Status::Reinitializing => LspStatus::Reinitializing,
                Status::Shutdown => LspStatus::Shutdown,
                Status::Failed => LspStatus::Failed,
            },
            error: error.map(str::to_owned),
        };
        let event = LspUpdatedEvent::envelope(
            event_envelope::now_event_id(),
            event_envelope::now_rfc3339(),
            &workspace,
            properties,
        );
        if let Err(error) = self.context.emit::<LspUpdatedEvent>(event) {
            tracing::debug!(%error, "the language service status could not be reported");
        }
    }
}

/// `lsp.updated` 的公开投影：按工作区路由，属性沿用契约给出的对外字段名。
fn public_events() -> Vec<ErasedMapping> {
    vec![
        EventMapping::<LspUpdatedEvent>::new(
            "language_service_updated",
            &["lsp.updated"],
            EventVisibility::Workspace,
            |event: &core_domain_events::EventEnvelope<LspUpdatedProperties>| {
                let properties = &event.properties;
                Some(Notification {
                    event_type: "lsp.updated",
                    scope: NotificationScope::Workspace {
                        workspace: properties.workspace.clone(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "status": match properties.status {
                            LspStatus::Initialized => "initialized",
                            LspStatus::Reinitializing => "reinitializing",
                            LspStatus::Shutdown => "shutdown",
                            LspStatus::Failed => "failed",
                        },
                        "error": properties.error,
                    }),
                })
            },
        )
        .into(),
    ]
}
