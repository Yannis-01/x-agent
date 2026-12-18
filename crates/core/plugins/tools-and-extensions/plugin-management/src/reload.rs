//! `server.reload` 的订阅者：重载插件时重新读取安装记录和启用状态，把已启用
//! 的插件携带的技能、命令、子代理和 MCP 服务器重新登记一遍，并报告结果。
//!
//! 这里只处理目录型插件自己的组件。基础目录（技能、命令、子代理的用户级和
//! 项目级文件）由各自类型的重载负责，两边不会重复计数。内置的 Cordis 插件
//! 由宿主装配，不在重载范围内；市场的重新读取是单独的操作，重载不改动市场
//! 注册表。

use crate::catalog::PluginCatalog;
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{ReloadPartResult, ReloadRequested, ReloadType};
use plugin_management_contracts::PluginError;
use std::sync::Arc;

/// 注册插件重载的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(
    context: &PluginRunContext,
    catalog: Arc<PluginCatalog>,
) -> Result<(), PluginError> {
    context
        .on(Listener::<ReloadRequested>::responder(move |_, request| {
            let catalog = Arc::clone(&catalog);
            async move {
                if request.target != ReloadType::Plugins {
                    return Ok(None);
                }
                let result = match catalog.reload(request.scope).await {
                    Ok(reloaded) => ReloadPartResult {
                        success: reloaded.refreshed,
                        failed: reloaded.failed.saturating_add(reloaded.extension_failed),
                        errors: reloaded
                            .errors
                            .into_iter()
                            .chain(reloaded.extension_errors)
                            .collect(),
                    },
                    Err(error) => ReloadPartResult {
                        failed: 1,
                        errors: vec![format!("plugins could not be reloaded: {error}")],
                        ..ReloadPartResult::default()
                    },
                };
                Ok(Some(result))
            }
        }))
        .map_err(|error| PluginError::Unavailable(error.to_string()))
        .map(|_| ())
}
