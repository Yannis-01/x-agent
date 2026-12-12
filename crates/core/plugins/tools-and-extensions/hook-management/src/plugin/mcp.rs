//! mcp_tool 型 hook 的执行器转发：调用时再查找 MCP 插件发布的执行器。
use cordis_plugin_sdk::PluginRunContext;
use mcp_contracts::hooks::{
    McpToolHookError, McpToolHookExecutor, McpToolHookExecutorService, McpToolHookFuture,
    McpToolHookOutput, McpToolHookRequest,
};

/// 持有插件上下文，在每次调用时解析当前代次的 MCP 执行器并转发请求。
pub(super) struct LazyMcpExecutor {
    pub ctx: PluginRunContext,
}

impl McpToolHookExecutor for LazyMcpExecutor {
    fn execute<'a>(
        &'a self,
        request: McpToolHookRequest,
    ) -> McpToolHookFuture<'a, Result<McpToolHookOutput, McpToolHookError>> {
        Box::pin(async move {
            let unavailable = || McpToolHookError::Execution("mcp executor unavailable".into());
            // 与 agent/prompt 相同：按目录解析，避免 inject 声明带来的重挂载退役。
            let service = self
                .ctx
                .context()
                .lease_visible::<McpToolHookExecutorService>()
                .map_err(|_| unavailable())?;
            let outcome = service
                .call_async(move |service| async move { service.0.execute(request).await })
                .await;
            outcome
        })
    }
}
