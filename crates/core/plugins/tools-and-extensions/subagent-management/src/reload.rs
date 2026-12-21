//! `server.reload` 的订阅者：重载子代理定义时重新扫描用户级、附加和项目级目录，
//! 并报告扫描结果。
//!
//! 文件型来源在每次查询时都重新扫描，定义文件的增删改不需要重载就能看到。
//! 重载只是立即再扫一遍并把结果报告出来，让调用方知道有没有定义文件没能
//! 加载。内置定义随程序发布，不参与统计；插件携带的定义由 `plugins` 类型的
//! 重载负责，两边不会重复计数。

use cordis_plugin_sdk::{Listener, PluginRunContext};
use core_runtime_services::server_lifecycle::{ReloadPartResult, ReloadRequested, ReloadType};
use std::sync::Arc;
use subagent_management_contracts::{AgentCatalogError, AgentSource, SubagentCatalogService};

/// 重载时统计的来源：项目级、附加和用户级定义目录。
const FILE_SOURCES: [AgentSource; 4] = [
    AgentSource::Project,
    AgentSource::Additional,
    AgentSource::User,
    AgentSource::Local,
];

/// 注册子代理定义重载的监听；监听句柄由插件代次持有，退役时随上下文撤销。
pub(crate) fn mount(
    context: &PluginRunContext,
    catalog: Arc<SubagentCatalogService>,
) -> Result<(), AgentCatalogError> {
    context
        .on(Listener::<ReloadRequested>::responder(move |_, request| {
            let catalog = Arc::clone(&catalog);
            async move {
                if request.target != ReloadType::Agents {
                    return Ok(None);
                }
                Ok(Some(reload(&catalog)))
            }
        }))
        .map(|_| ())
        .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))
}

/// 重载子代理定义。发现数是同名裁决后的定义数量；没能加载的定义文件、
/// 扫描本身失败的各计一次失败。
fn reload(catalog: &SubagentCatalogService) -> ReloadPartResult {
    let mut result = ReloadPartResult::default();
    match catalog.rescan(&FILE_SOURCES) {
        Ok(scan) => {
            result.success = u64::try_from(scan.found.len()).unwrap_or(u64::MAX);
            result.failed = u64::try_from(scan.skipped.len()).unwrap_or(u64::MAX);
            result.errors.extend(
                scan.skipped
                    .iter()
                    .map(|(entry, reason)| format!("{entry}.md could not be loaded: {reason}")),
            );
        }
        Err(error) => {
            result.failed = 1;
            result
                .errors
                .push(format!("agent definitions could not be rescanned: {error}"));
        }
    }
    result
}
