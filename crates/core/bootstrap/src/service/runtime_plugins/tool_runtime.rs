//! 可写服务启动时挂载工具运行时，供权限等插件通过公共事件总线接入。
use super::BuiltinRuntime;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_rs::Service;
use core_contracts::PluginId;
use std::{io, num::NonZeroUsize, sync::Arc};
use tool_execution_contracts::{ToolAuthority, ToolRuntimeService};

fn recorder() -> io::Result<observability_service_contracts::OperationRecorder> {
    let n = |v| NonZeroUsize::new(v).expect("nonzero limit");
    let limits = OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    };
    OperationRecordsHost::new(limits)
        .map(|host| host.recorder())
        .map_err(|error| io::Error::other(error.to_string()))
}

/// 启动时装配好的工具运行时句柄：Service 用于注册和调用，Authority 用于
/// 为可信调用方铸造 caller 与作用域。
pub struct ToolRuntimeHandle {
    pub service: Arc<ToolRuntimeService>,
    pub authority: Arc<ToolAuthority>,
    pub policies: Arc<codeagent_plugin_tool_runtime::AgentPolicyRegistry>,
}

/// 挂载工具运行时；这里只提供技术默认限额，作用域与必需策略由调用方按需配置。
#[cfg(test)]
pub(super) async fn mount(runtime: &mut BuiltinRuntime) -> io::Result<ToolRuntimeHandle> {
    mount_with_recovery(runtime, None).await
}

pub(super) async fn mount_with_recovery(
    runtime: &mut BuiltinRuntime,
    journal: Option<crate::service::execution_recovery::Journal>,
) -> io::Result<ToolRuntimeHandle> {
    let authority = Arc::new(ToolAuthority::new());
    let host = ToolRuntimeHost::new(
        Arc::clone(&authority),
        ToolRuntimeLimits::default(),
        tokio::runtime::Handle::current(),
        recorder()?,
    )
    .map_err(io::Error::other)?;
    let policies = Arc::clone(host.agent_policies());
    let host = match journal {
        Some(journal) => host
            .with_dispatch_admission(move |sid, run, call, name, args| {
                journal.admit_effect(sid, run, call, name, args)
            })
            .map_err(io::Error::other)?,
        None => host,
    };
    let id = PluginId::from(ToolRuntimeService::NAME);
    runtime
        .mount(id, ToolRuntimeProviderPlugin, Arc::new(host))
        .await?;
    let service = runtime
        .service::<ToolRuntimeService>()
        .map_err(|error| io::Error::other(error.to_string()))?;
    Ok(ToolRuntimeHandle {
        service,
        authority,
        policies,
    })
}

pub(super) async fn retire(runtime: &mut BuiltinRuntime) -> io::Result<()> {
    runtime
        .unmount(&PluginId::from(ToolRuntimeService::NAME))
        .await
        .map(|_| ())
}
