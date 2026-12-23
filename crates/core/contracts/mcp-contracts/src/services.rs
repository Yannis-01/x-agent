//! MCP 的 Cordis Service 槽。
//!
//! 槽里是查询、配置写入、连接管理和工具调用。配置文件、子进程和工具运行时
//! 的登记都留在 mcp 插件内部。

use crate::config::{McpAddOutcome, McpAddRequest, McpRemovedServer, McpScope};
use crate::error::McpError;
use crate::status::{
    ElicitationAction, McpElicitation, McpReadResult, McpResourceInfo, McpServerStatus,
    McpServerSummary, McpToolInfo, McpToolResult,
};
use cordis_rs::Service;
use serde_json::Value;
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

/// Service 槽里异步操作返回的将来。
pub type McpFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, McpError>> + Send + 'a>>;

/// MCP 插件提供的能力。
pub trait McpBackend: Send + Sync + 'static {
    /// 当前已连接的服务器和它们各自提供的工具数，按服务器名排序。
    ///
    /// 这个方法同步返回，供组装请求上下文这类不能等待的场合使用；结果由实现
    /// 随连接状态更新，可能比 [`McpBackend::servers`] 略旧。默认没有服务器。
    fn connected_servers(&self) -> Vec<McpServerSummary> {
        Vec::new()
    }
    /// 重新读取配置，返回每台服务器当前的状态，按服务器名排序。
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>>;
    /// 让项目级的配置改从 `directory` 读取，并在后台让连接与新的配置一致。调用方
    /// 可以接着调用 [`McpBackend::servers`]，此时新连接的服务器可能还在连接中。
    /// 只提供固定配置的实现可以不改变来源目录。
    fn switch_directory(&self, directory: PathBuf) -> McpFuture<'_, ()> {
        let _ = directory;
        Box::pin(async { Ok(()) })
    }
    /// 添加一台服务器并连接它。
    fn add(&self, request: McpAddRequest) -> McpFuture<'_, McpAddOutcome>;
    /// 从 `scope` 里移除名为 `name` 的服务器。`scope` 为空时移除生效的那一个。
    fn remove(&self, name: &str, scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer>;
    /// 项目本地级（`scope` 为 `local`）的服务器保存在用户级状态文件的
    /// `projects["<目录键>"]` 下，这里给出这个目录键。接口用它说明这类服务器写到了
    /// 哪里，与同在一个文件里的用户级服务器区分。
    ///
    /// 默认不提供；不写配置文件的实现可以不覆盖它。
    fn local_project_key(&self) -> McpFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    /// 连接或重新连接一台服务器，返回它的状态。
    fn connect(&self, name: &str) -> McpFuture<'_, McpServerStatus>;
    /// 断开一台服务器并把它记为停用，返回它的状态。
    fn disconnect(&self, name: &str) -> McpFuture<'_, McpServerStatus>;
    /// 断开全部已连接的服务器，不改动停用列表。返回成功断开的数量。
    fn disconnect_all(&self) -> McpFuture<'_, usize>;
    /// 已连接的服务器提供的工具，按服务器名和工具名排序。
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>>;
    /// 重新读取 `server` 的工具清单并更新它在工具运行时里的登记，返回刷新后的清单。
    ///
    /// 默认按不支持处理；只读的实现可以不覆盖它。
    fn refresh_tools(&self, server: &str) -> McpFuture<'_, Vec<McpToolInfo>> {
        let _ = server;
        Box::pin(async {
            Err(McpError::Unsupported(
                "tool refresh is not supported".to_owned(),
            ))
        })
    }
    /// `server` 提供的资源。服务器没有声明 `resources` 能力时返回空表。
    fn list_resources(&self, server: &str) -> McpFuture<'_, Vec<McpResourceInfo>> {
        let _ = server;
        Box::pin(async {
            Err(McpError::Unsupported(
                "resources are not supported".to_owned(),
            ))
        })
    }
    /// 读取 `server` 上地址为 `uri` 的资源。
    fn read_resource(&self, server: &str, uri: &str) -> McpFuture<'_, McpReadResult> {
        let _ = (server, uri);
        Box::pin(async {
            Err(McpError::Unsupported(
                "resources are not supported".to_owned(),
            ))
        })
    }
    /// 调用 `server` 上的工具 `tool`。
    fn call_tool(&self, server: &str, tool: &str, arguments: Value)
    -> McpFuture<'_, McpToolResult>;
    /// 当前等待答复的问询。
    fn elicitations(&self) -> McpFuture<'_, Vec<McpElicitation>>;
    /// 答复 `server` 的一条问询。给出 `elicitation_id` 时按标识匹配，否则匹配这个
    /// 服务器最早的一条。答复的内容随 `action` 为 [`ElicitationAction::Accept`] 时才有。
    fn reply_elicitation(
        &self,
        server: &str,
        elicitation_id: Option<&str>,
        action: ElicitationAction,
        content: Option<Value>,
    ) -> McpFuture<'_, ()>;
}

/// MCP 的进程内入口。Service 名是 `codeagent.mcp`。
#[derive(Clone)]
pub struct McpService(Arc<dyn McpBackend>);

impl McpService {
    /// 用一个实现创建 Service。
    pub fn new(backend: impl McpBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 共享一个已有的实现创建 Service。
    pub fn from_arc(backend: Arc<dyn McpBackend>) -> Self {
        Self(backend)
    }

    /// 当前已连接的服务器和它们各自提供的工具数，按服务器名排序。
    ///
    /// 结果随连接状态更新，供不能等待的场合同步读取。
    #[must_use]
    pub fn connected_servers(&self) -> Vec<McpServerSummary> {
        self.0.connected_servers()
    }

    /// 重新读取配置，返回每台服务器当前的状态，按服务器名排序。
    ///
    /// # Errors
    ///
    /// 配置无法读取时返回 [`McpError::Io`] 或 [`McpError::Unavailable`]。
    pub async fn servers(&self) -> Result<Vec<McpServerStatus>, McpError> {
        self.0.servers().await
    }

    /// 添加一台服务器并连接它。
    ///
    /// # Errors
    ///
    /// 配置不合法、已有同名服务器而不允许覆盖，或者配置文件无法写入时返回错误。
    /// 连接失败不返回错误，而是体现在返回的状态里。
    pub async fn add(&self, request: McpAddRequest) -> Result<McpAddOutcome, McpError> {
        self.0.add(request).await
    }

    /// 从 `scope` 里移除名为 `name` 的服务器。`scope` 为空时移除生效的那一个。
    ///
    /// # Errors
    ///
    /// 没有这个服务器，或者配置文件无法改写时返回错误。
    pub async fn remove(
        &self,
        name: &str,
        scope: Option<McpScope>,
    ) -> Result<McpRemovedServer, McpError> {
        self.0.remove(name, scope).await
    }

    /// 项目本地级的服务器在用户级状态文件里的目录键。实现不提供时返回空值。
    pub async fn local_project_key(&self) -> Option<String> {
        self.0.local_project_key().await.ok().flatten()
    }

    /// 让项目级的配置改从 `directory` 读取，并在后台让连接与新的配置一致。
    ///
    /// # Errors
    ///
    /// 登记表已经停止处理请求时返回错误。
    pub async fn switch_directory(&self, directory: PathBuf) -> Result<(), McpError> {
        self.0.switch_directory(directory).await
    }
    /// 连接或重新连接一台服务器，返回它的状态。
    ///
    /// # Errors
    ///
    /// 没有这个服务器，或者它被停用、等待审批时返回错误。连接失败不返回错误，
    /// 而是体现在返回状态里。
    pub async fn connect(&self, name: &str) -> Result<McpServerStatus, McpError> {
        self.0.connect(name).await
    }

    /// 断开一台服务器并把它记为停用，返回它的状态。
    ///
    /// # Errors
    ///
    /// 没有这个服务器，或者停用列表无法写入时返回错误。
    pub async fn disconnect(&self, name: &str) -> Result<McpServerStatus, McpError> {
        self.0.disconnect(name).await
    }

    /// 断开全部已连接的服务器，不改动停用列表。返回成功断开的数量。
    pub async fn disconnect_all(&self) -> Result<usize, McpError> {
        self.0.disconnect_all().await
    }

    /// 已连接的服务器提供的工具，按服务器名和工具名排序。
    pub async fn tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        self.0.tools().await
    }

    /// 重新读取 `server` 的工具清单并更新它在工具运行时里的登记，返回刷新后的清单。
    ///
    /// # Errors
    ///
    /// 没有这个服务器、它没有连接，或者清单读取失败时返回错误。
    pub async fn refresh_tools(&self, server: &str) -> Result<Vec<McpToolInfo>, McpError> {
        self.0.refresh_tools(server).await
    }

    /// `server` 提供的资源。服务器没有声明 `resources` 能力时返回空表。
    ///
    /// # Errors
    ///
    /// 没有这个服务器、它没有连接，或者清单读取失败时返回错误。
    pub async fn list_resources(&self, server: &str) -> Result<Vec<McpResourceInfo>, McpError> {
        self.0.list_resources(server).await
    }

    /// 读取 `server` 上地址为 `uri` 的资源。
    ///
    /// # Errors
    ///
    /// 没有这个服务器、它没有连接、没有声明 `resources` 能力，或者读取失败时返回错误。
    pub async fn read_resource(&self, server: &str, uri: &str) -> Result<McpReadResult, McpError> {
        self.0.read_resource(server, uri).await
    }

    /// 调用 `server` 上的工具 `tool`。
    ///
    /// # Errors
    ///
    /// 服务器没有连接、没有这个工具，或者调用失败时返回错误。
    pub async fn call_tool(
        &self,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<McpToolResult, McpError> {
        self.0.call_tool(server, tool, arguments).await
    }

    /// 当前等待答复的问询。
    pub async fn elicitations(&self) -> Result<Vec<McpElicitation>, McpError> {
        self.0.elicitations().await
    }

    /// 答复 `server` 的一条问询。
    ///
    /// # Errors
    ///
    /// 这个服务器没有等待答复的问询，或者标识对不上时返回错误。
    pub async fn reply_elicitation(
        &self,
        server: &str,
        elicitation_id: Option<&str>,
        action: ElicitationAction,
        content: Option<Value>,
    ) -> Result<(), McpError> {
        self.0
            .reply_elicitation(server, elicitation_id, action, content)
            .await
    }
}

impl Service for McpService {
    const NAME: &'static str = "codeagent.mcp";
}
