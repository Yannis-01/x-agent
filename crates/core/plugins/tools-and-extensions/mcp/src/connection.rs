//! 与一台 MCP 服务器建立连接。
//!
//! 协议握手、分页和服务器发来的通知由 `rmcp` 负责。这里只做三件事：按配置
//! 建立传输、把服务器的通知转给登记表、把服务器的问询转给问询登记表。
//! stdio 服务器的进程由启动器端口启动（见 `mcp_contracts::McpStdioLauncher`），
//! 这里只使用它的输入输出流。

use crate::elicitation::{ELICITATION_WAIT, ElicitationRegistry, Reply};
use crate::registry::ServerEvent;
use mcp_contracts::{
    McpCapabilities, McpReadResult, McpResourceContent, McpResourceInfo, McpToolInfo,
};
use mcp_contracts::{
    McpElicitationMode, McpServerEntry, McpStdioCommand, McpStdioLauncher, McpStdioProcess,
    McpTransportConfig,
};
use rmcp::ClientHandler;
use rmcp::model::ResourceContents;
use rmcp::model::{
    ClientCapabilities, ClientConfig, ElicitRequestParams, ElicitResult, ElicitationAction,
    ElicitationCapability, ErrorData, Implementation,
};
use rmcp::service::{NotificationContext, RequestContext, RoleClient, RunningService, ServiceExt};
use rmcp::transport::IntoTransport;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// 留作失败原因的子进程标准错误的上限。
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// 握手允许的时间。用 `npx` 这类命令启动的服务器第一次运行时要先下载程序包，
/// 所以留出比较宽裕的时间。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct Linked {
    /// 连接。
    pub connection: Connection,
    /// 服务器提供的工具，按工具名排序。
    pub tools: Vec<McpToolInfo>,
    /// 握手时协商出的能力。
    pub capabilities: McpCapabilities,
}

impl Linked {
    /// 这条连接的代次，与登记表发出的关闭事件里的一致。
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.connection.generation
    }
}

/// 一条已经完成握手的连接。
pub(crate) struct Connection {
    /// 用来向服务器发送请求。
    pub peer: rmcp::service::Peer<RoleClient>,
    /// 这条连接的代次，与 [`ServerEvent::Closed`] 里的一致。
    pub generation: u64,
    cancel: CancelOnDrop,
}

impl Connection {
    /// 断开连接。之后向这台服务器的请求会以连接已关闭结束。
    pub(crate) fn close(&self) {
        self.cancel.0.cancel();
    }
}

/// 释放时取消连接。登记表被整体丢弃时，连接的服务循环随之结束。
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// 连接失败的原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConnectFailure {
    /// 发生了什么。
    pub message: String,
    /// 子进程标准错误的末尾；本地子进程以外为空。
    pub stderr_tail: String,
}

impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)?;
        if !self.stderr_tail.trim().is_empty() {
            formatter.write_str(": ")?;
            formatter.write_str(self.stderr_tail.trim())?;
        }
        Ok(())
    }
}

/// 建立连接所需的运行环境。
pub(crate) struct Link {
    /// 服务器名，用在事件里。
    pub server: String,
    /// 这条连接的代次。
    pub generation: u64,
    /// 事件接收方。
    pub events: mpsc::UnboundedSender<ServerEvent>,
    /// 问询登记表。
    pub elicitations: Arc<ElicitationRegistry>,
    /// 子进程的工作目录。
    pub directory: Arc<Path>,
    /// 启动 stdio 服务器的端口，由宿主提供。
    pub launcher: Arc<dyn McpStdioLauncher>,
}

/// 呈现给服务器的客户端身份和回调。
struct ClientEvents {
    server: String,
    events: mpsc::UnboundedSender<ServerEvent>,
    elicitations: Arc<ElicitationRegistry>,
}

impl ClientHandler for ClientEvents {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        capabilities.elicitation = Some(ElicitationCapability::new());
        let mut info = Implementation::default();
        info.name = "codeagent".to_owned();
        info.version = env!("CARGO_PKG_VERSION").to_owned();
        ClientConfig::new(capabilities, info)
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        // 接收方已经退出时无事可做；连接随后会以关闭事件收尾。
        let event = ServerEvent::ToolsChanged {
            server: self.server.clone(),
        };
        if self.events.send(event).is_err() {
            mcp_log!(
                Debug,
                "the MCP registry is no longer listening",
                "error.type" = "channel_closed"
            );
        }
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let request = match request {
            ElicitRequestParams::FormElicitationParams {
                message,
                requested_schema,
                ..
            } => {
                let schema =
                    serde_json::to_value(&requested_schema).unwrap_or(serde_json::Value::Null);
                Some((
                    message,
                    None,
                    McpElicitationMode::Form {
                        requested_schema: schema,
                    },
                ))
            }
            ElicitRequestParams::UrlElicitationParams {
                message,
                url,
                elicitation_id,
                ..
            } => Some((
                message,
                (!elicitation_id.is_empty()).then_some(elicitation_id),
                McpElicitationMode::Url { url },
            )),
            // `rmcp` 可能增加新的问询模式；无法呈现给用户时按拒绝处理，服务器可以继续。
            _ => None,
        };
        let Some((message, id, mode)) = request else {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        };
        // 先经过 mcp.elicitation，没有 Hook 作出决定时才交给用户；用户的答复再经过
        // mcp.elicitation_result。
        let reply = self
            .elicitations
            .request(
                &self.server,
                &message,
                id.as_deref(),
                mode,
                ELICITATION_WAIT,
            )
            .await;
        Ok(match reply {
            Reply::Accept(content) => {
                ElicitResult::new(ElicitationAction::Accept).with_content(content)
            }
            Reply::Decline => ElicitResult::new(ElicitationAction::Decline),
            Reply::Cancel => ElicitResult::new(ElicitationAction::Cancel),
        })
    }
}

/// 建立传输并完成握手，然后列出工具。
///
/// # Errors
///
/// 传输无法建立、握手超时、服务器拒绝握手，或者工具清单无法取得时，返回可以
/// 直接展示给用户的原因。
pub(crate) async fn connect(entry: &McpServerEntry, link: &Link) -> Result<Linked, ConnectFailure> {
    let events = ClientEvents {
        server: link.server.clone(),
        events: link.events.clone(),
        elicitations: Arc::clone(&link.elicitations),
    };
    // 配置里的 `timeout` 是单次工具调用的上限，不用在握手上。
    let timeout = CONNECT_TIMEOUT;
    // 三种传输的类型不同，这里统一成一个将来再等待。
    let established: Pin<Box<dyn Future<Output = Result<Connection, ConnectFailure>> + Send>> =
        match &entry.transport {
            McpTransportConfig::Stdio { command, args, env } => {
                let mut process = launch(link, command, args, env).await?;
                let Some(pipes) = process.take_pipes() else {
                    return Err(ConnectFailure {
                        message: "the server process has no standard streams".to_owned(),
                        stderr_tail: String::new(),
                    });
                };
                let tail = pipes.stderr.map(|stderr| {
                    let tail = Arc::new(Mutex::new(Tail { bytes: Vec::new() }));
                    tokio::spawn(keep_stderr_tail(stderr, Arc::clone(&tail)));
                    tail
                });
                let transport = (pipes.stdout, pipes.stdin).into_transport();
                Box::pin(async move {
                    let failure = |message: String| ConnectFailure {
                        message,
                        stderr_tail: tail.as_deref().map(tail_text).unwrap_or_default(),
                    };
                    serve(events, transport, link, timeout, process)
                        .await
                        .map_err(failure)
                })
            }
            McpTransportConfig::Http { url, headers } => {
                let transport = StreamableHttpClientTransport::from_config(
                    http_config(url, headers).map_err(|message| ConnectFailure {
                        message,
                        stderr_tail: String::new(),
                    })?,
                );
                Box::pin(async move {
                    serve(events, transport, link, timeout, ())
                        .await
                        .map_err(|message| ConnectFailure {
                            message,
                            stderr_tail: String::new(),
                        })
                })
            }
            McpTransportConfig::Sse { .. } => {
                return Err(ConnectFailure {
                    message: "the sse transport is not available yet; use \"http\" or \"stdio\""
                        .to_owned(),
                    stderr_tail: String::new(),
                });
            }
            McpTransportConfig::Ws { .. } => {
                return Err(ConnectFailure {
                    message: "the ws transport is not available yet; use \"http\" or \"stdio\""
                        .to_owned(),
                    stderr_tail: String::new(),
                });
            }
        };
    let connection = established.await?;
    let capabilities = connection
        .peer
        .peer_info()
        .map(|info| capabilities(info.as_ref()));
    let capabilities = capabilities.unwrap_or_default();
    let tools = list_tools(&connection.peer, entry)
        .await
        .map_err(|message| ConnectFailure {
            message,
            stderr_tail: String::new(),
        })?;
    Ok(Linked {
        connection,
        tools,
        capabilities,
    })
}

/// 把握手结果里声明的能力记下来。没有握手结果时按什么都没有处理。
fn capabilities(info: &rmcp::model::ServerPeerInfo) -> McpCapabilities {
    let declared = &info.capabilities;
    McpCapabilities {
        resources: declared.resources.is_some(),
        tools: declared.tools.is_some(),
        prompts: declared.prompts.is_some(),
    }
}

/// 经宿主提供的端口启动服务器。命令无法启动时，原因里带有启动器给出的说明。
async fn launch(
    link: &Link,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Box<dyn McpStdioProcess>, ConnectFailure> {
    link.launcher
        .launch(&McpStdioCommand {
            command: command.to_owned(),
            args: args.to_vec(),
            env: env.clone(),
            directory: link.directory.as_ref().to_path_buf(),
        })
        .await
        .map_err(|error| ConnectFailure {
            message: error.message,
            stderr_tail: String::new(),
        })
}

/// 连接结束后需要回收的资源；本地子进程以外没有。
trait Cleanup: Send + 'static {
    fn finish(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// 什么也不回收。
impl Cleanup for () {
    fn finish(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

/// 关闭服务器的标准输入并等待它退出。
impl Cleanup for Box<dyn McpStdioProcess> {
    fn finish(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        (**self).shutdown()
    }
}

async fn serve<T, E, A, C>(
    events: ClientEvents,
    transport: T,
    link: &Link,
    timeout: Duration,
    mut cleanup: C,
) -> Result<Connection, String>
where
    T: IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
    C: Cleanup,
{
    let cancel = CancellationToken::new();
    let handshake = events.serve_with_ct(transport, cancel.clone());
    tokio::pin!(handshake);
    let running = match tokio::time::timeout(timeout, handshake).await {
        Ok(Ok(running)) => running,
        Ok(Err(error)) => {
            cleanup.finish().await;
            return Err(format!("the server refused the handshake: {error}"));
        }
        Err(_elapsed) => {
            cleanup.finish().await;
            return Err(format!(
                "the server did not complete the handshake within {} seconds",
                timeout.as_secs()
            ));
        }
    };
    Ok(Connection::with_monitor(running, link, cancel, cleanup))
}

impl Connection {
    /// 记下服务循环，并在它结束时回收资源、通知登记表。监视任务持有服务循环，
    /// 所以它结束时传输已经关闭。
    fn with_monitor<C: Cleanup>(
        running: RunningService<RoleClient, ClientEvents>,
        link: &Link,
        cancel: CancellationToken,
        mut cleanup: C,
    ) -> Self {
        let peer = running.peer().clone();
        let server = link.server.clone();
        let generation = link.generation;
        let events = link.events.clone();
        tokio::spawn(async move {
            let reason = match running.waiting().await {
                Ok(rmcp::service::QuitReason::Closed) => "closed",
                Ok(rmcp::service::QuitReason::Cancelled) => "cancelled",
                _ => "task_failed",
            };
            cleanup.finish().await;
            mcp_log!(Debug, "an MCP connection ended", reason);
            let event = ServerEvent::Closed { server, generation };
            if events.send(event).is_err() {
                mcp_log!(
                    Debug,
                    "the MCP registry is no longer listening",
                    "error.type" = "channel_closed"
                );
            }
        });
        Self {
            peer,
            generation: link.generation,
            cancel: CancelOnDrop(cancel),
        }
    }
}

/// 子进程标准错误的末尾。
struct Tail {
    bytes: Vec<u8>,
}

fn tail_text(tail: &Mutex<Tail>) -> String {
    match tail.lock() {
        Ok(tail) => String::from_utf8_lossy(&tail.bytes).into_owned(),
        Err(poisoned) => String::from_utf8_lossy(&poisoned.into_inner().bytes).into_owned(),
    }
}

/// 保留标准错误的末尾，供连接失败时说明原因。内容不写进日志。
async fn keep_stderr_tail(stderr: mcp_contracts::McpStdioReader, tail: Arc<Mutex<Tail>>) {
    let mut lines = BufReader::new(stderr).lines();
    let mut kept: VecDeque<String> = VecDeque::new();
    let mut bytes = 0;
    while let Ok(Some(line)) = lines.next_line().await {
        bytes += line.len() + 1;
        kept.push_back(line);
        while bytes > STDERR_TAIL_BYTES {
            match kept.pop_front() {
                Some(dropped) => bytes -= dropped.len() + 1,
                None => break,
            }
        }
        let mut tail = match tail.lock() {
            Ok(tail) => tail,
            Err(poisoned) => poisoned.into_inner(),
        };
        tail.bytes.clear();
        for line in &kept {
            tail.bytes.extend_from_slice(line.as_bytes());
            tail.bytes.push(b'\n');
        }
    }
}

/// 列出服务器的工具，应用配置里的覆盖并按工具名排序。
///
/// # Errors
///
/// 服务器没有按时回答，或者回答无法解析时返回原因。
pub(crate) async fn list_tools(
    peer: &rmcp::service::Peer<RoleClient>,
    entry: &McpServerEntry,
) -> Result<Vec<McpToolInfo>, String> {
    let listed = tokio::time::timeout(LIST_TIMEOUT, peer.list_all_tools())
        .await
        .map_err(|_| "the server did not answer the tool list in time".to_owned())?
        .map_err(|error| format!("the tool list cannot be read: {error}"))?;
    let mut tools: Vec<McpToolInfo> = listed
        .into_iter()
        .filter_map(|tool| {
            let override_ = entry.tool_override(&tool.name);
            // 配置里停用的工具不提供给模型。
            if override_.is_some_and(|override_| !override_.enabled) {
                return None;
            }
            Some(tool_info(
                entry,
                tool,
                override_.and_then(|override_| override_.description.clone()),
            ))
        })
        .collect();
    tools.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(tools)
}

fn tool_info(
    entry: &McpServerEntry,
    tool: rmcp::model::Tool,
    description: Option<String>,
) -> McpToolInfo {
    McpToolInfo {
        server: entry.name.clone(),
        description: description
            .or_else(|| tool.description.map(|description| description.into_owned()))
            .unwrap_or_default(),
        input_schema: serde_json::Value::Object(tool.input_schema.as_ref().clone()),
        read_only: tool
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint)
            .unwrap_or(false),
        name: tool.name.to_string(),
    }
}

/// 等待工具清单的时间。
const LIST_TIMEOUT: Duration = Duration::from_secs(60);

/// 列出服务器的资源，按地址排序。
///
/// # Errors
///
/// 服务器没有按时回答，或者回答无法解析时返回原因。
pub(crate) async fn list_resources(
    peer: &rmcp::service::Peer<RoleClient>,
    server: &str,
) -> Result<Vec<McpResourceInfo>, String> {
    let listed = tokio::time::timeout(LIST_TIMEOUT, peer.list_all_resources())
        .await
        .map_err(|_| "the server did not answer the resource list in time".to_owned())?
        .map_err(|error| format!("the resource list cannot be read: {error}"))?;
    Ok(listed
        .into_iter()
        .map(|resource| McpResourceInfo {
            server: server.to_owned(),
            uri: resource.uri.to_string(),
            name: resource.name.to_string(),
            mime_type: resource.mime_type,
            description: resource.description,
        })
        .collect())
}

/// 读取一项资源。
///
/// # Errors
///
/// 服务器没有按时回答，或者回答无法解析时返回原因。
pub(crate) async fn read_resource(
    peer: &rmcp::service::Peer<RoleClient>,
    uri: &str,
) -> Result<McpReadResult, String> {
    let result = tokio::time::timeout(
        LIST_TIMEOUT,
        peer.read_resource(rmcp::model::ReadResourceRequestParams::new(uri)),
    )
    .await
    .map_err(|_| "the server did not answer the resource read in time".to_owned())?
    .map_err(|error| format!("the resource cannot be read: {error}"))?;
    let contents = result
        .contents
        .into_iter()
        .map(|contents| match contents {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => McpResourceContent {
                uri,
                mime_type,
                text: Some(text),
                blob: None,
            },
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => McpResourceContent {
                uri,
                mime_type,
                text: None,
                blob: Some(blob),
            },
            _ => McpResourceContent {
                uri: uri.to_owned(),
                mime_type: None,
                text: Some("an unsupported resource content".to_owned()),
                blob: None,
            },
        })
        .collect();
    Ok(McpReadResult { contents })
}

fn http_config(
    url: &str,
    headers: &BTreeMap<String, String>,
) -> Result<StreamableHttpClientTransportConfig, String> {
    let mut custom = HashMap::with_capacity(headers.len());
    for (name, value) in headers {
        let name = http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("the header name \"{name}\" is not valid"))?;
        let value = http::HeaderValue::from_str(value)
            .map_err(|_| format!("the value of header \"{}\" is not valid", name.as_str()))?;
        custom.insert(name, value);
    }
    Ok(StreamableHttpClientTransportConfig::with_uri(url.to_owned()).custom_headers(custom))
}
