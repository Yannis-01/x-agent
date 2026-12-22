//! `server.reload` 的订阅者：重载旧 CodeAgent 扩展脚本时重新扫描来源，
//! 把新增的入口登记进桥接层、把消失的入口注销，并报告结果。
//!
//! 只处理 `ReloadType::Extensions`。插件携带的扩展由 `plugins` 类型的重载
//! 负责，两边的 ID 空间不同（旧扩展的 ID 不带 `plugin-extension:` 前缀），
//! 不会互相覆盖。
//!
//! 旧扩展在挂载时由宿主按会话授权登记（`register_plugin`，没有策略）。
//! 重载沿用同一规则：新增的入口按宿主给出的会话授权登记，消失的入口按
//! ID 注销。注销不会为了卸载而拉起单元；单元就绪时先发送 `plugin/unload`。

use crate::{
    LOG_TARGET,
    plugin::discovery::{self, DiscoverySources},
};
use codeagent_compatibility_plugin_host_manager::{SidecarBridge, SidecarError};
use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{ReloadPartResult, ReloadRequested, ReloadType};
use std::{io, sync::Arc};

/// 解析一个旧扩展 ID 被授权的会话；空列表表示不登记（与会话过滤的挂载规则一致）。
pub type LegacySessionGrants = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// 重载旧扩展需要的句柄。
pub struct LegacyReloadSources {
    pub bridge: SidecarBridge,
    pub workspace: Arc<str>,
    pub discovery: DiscoverySources,
    /// 会话范围的桥接上按它裁剪授权；非会话范围时为空，登记为全部会话。
    pub grants: Option<LegacySessionGrants>,
}

/// 注册扩展重载的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(context: &PluginRunContext, sources: LegacyReloadSources) -> io::Result<()> {
    let sources = Arc::new(sources);
    context
        .on(Listener::<ReloadRequested>::responder(move |_, request| {
            let sources = Arc::clone(&sources);
            async move {
                if request.target != ReloadType::Extensions {
                    return Ok(None);
                }
                Ok(Some(reload(&sources).await))
            }
        }))
        .map(|_| ())
        .map_err(io::Error::other)
}

/// 失败原因：优先用协议里的说明，没有时退回错误种类。
fn error_reason(error: &SidecarError) -> String {
    error
        .detail
        .clone()
        .unwrap_or_else(|| format!("{:?}", error.kind))
}

/// 重载旧扩展。成功数是本次新登记与注销的入口数之和；每次登记或注销失败
/// 各计一次失败并附带原因。重新扫描本身不会失败：无法读取的来源按空处理。
async fn reload(sources: &LegacyReloadSources) -> ReloadPartResult {
    let mut result = ReloadPartResult::default();
    let entries = discovery::discover_extensions(&sources.discovery).await;
    let wanted = discovery::plugin_ids(&entries);
    let wanted_ids: std::collections::HashSet<&str> =
        wanted.iter().map(|(id, _)| id.as_str()).collect();
    let registered = sources
        .bridge
        .registered_plugin_ids()
        .await
        .into_iter()
        // 只管旧扩展：插件扩展由 plugins 重载负责，不能在这里被注销。
        .filter(|id| !id.starts_with(crate::EXTENSION_PREFIX))
        .collect::<Vec<_>>();

    for plugin_id in registered {
        if wanted_ids.contains(plugin_id.as_str()) {
            continue;
        }
        match sources.bridge.unregister_legacy_extension(&plugin_id).await {
            Ok(()) => result.success = result.success.saturating_add(1),
            Err(error) => {
                result.failed = result.failed.saturating_add(1);
                result.errors.push(format!(
                    "{plugin_id} could not be unregistered: {}",
                    error_reason(&error)
                ));
            }
        }
    }

    let registered_now: std::collections::HashSet<String> = sources
        .bridge
        .registered_plugin_ids()
        .await
        .into_iter()
        .collect();
    for (plugin_id, entry) in wanted {
        if registered_now.contains(&plugin_id) {
            continue;
        }
        let mut request = discovery::load_request(&entry, &sources.workspace, plugin_id.clone());
        if let Some(grants) = &sources.grants {
            let sessions = grants(&plugin_id);
            if sessions.is_empty() {
                continue;
            }
            for grant in &mut request.grants {
                grant.session_ids = sessions.clone();
                // 会话 profile 只放行 hook 与事件，不授予 SDK 写入。
                grant.capabilities.clear();
            }
        }
        if let Err(error) = sources.bridge.register_legacy_entry(request).await {
            result.failed = result.failed.saturating_add(1);
            result.errors.push(format!(
                "{plugin_id} could not be registered: {}",
                error_reason(&error)
            ));
        } else {
            result.success = result.success.saturating_add(1);
            agent_telemetry::event!(Info, "CodeAgent extension registered by reload");
            tracing::info!(
                target: LOG_TARGET,
                plugin_id = %plugin_id,
                entry = %entry.display(),
                "CodeAgent extension registered by reload"
            );
        }
    }
    result
}
