//! MCP 登记表。
//!
//! 全部可变状态集中在一个任务里：每台服务器处在未连接、连接中、已连接还是失败，
//! 以及它登记在工具运行时里的工具。调用方通过消息提出请求；连接的建立在独立的
//! 任务里进行，完成后以事件回到这里，所以一条慢连接不会挡住其他请求。
//!
//! 登记表被整体丢弃时，连接和工具登记随各自的守卫一起回收。

pub mod receipts;
use crate::config;
use crate::connection::{self, ConnectFailure, Link, Linked};
use crate::decision::{self, Verdict};
use crate::elicitation::{ElicitationRegistry, InFlightSessions};
use crate::events;
use crate::store::{ConfigStore, ListKey, WritableScope};
use crate::tools::{self, ToolSet};
use codeagent_plugin_tool_runtime::ToolSessionDiscoveryService;
use cordis_plugin_sdk::Context;
use mcp_contracts::{
    ConfigChangeAction, ConfigChanged, ConfigChangedEvent, ElicitationAction, McpAddOutcome,
    McpAddRequest, McpAddSource, McpBackend, McpCapabilities, McpConfigOrigin, McpContent,
    McpElicitation, McpError, McpFuture, McpReadResult, McpRemovedServer, McpResourceInfo,
    McpScope, McpServerEntry, McpServerState, McpServerStatus, McpServerSummary, McpService,
    McpStdioLauncher, McpToolHookError, McpToolHookExecutor, McpToolHookFuture, McpToolHookOutput,
    McpToolHookRequest, McpToolInfo, McpToolResult, ToolsChanged, ToolsChangedEvent,
};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ResourceContents};
use rmcp::service::ServiceError;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tool_execution_contracts::{ScopeKey, ToolRuntimeService};

/// 没有配置 `timeout` 时，一次工具调用允许的毫秒数，与设计规定的五分钟一致。
const DEFAULT_CALL_TIMEOUT_MS: u64 = 300_000;
/// 重载时等待各台服务器（重新）连接的上限。握手上限是 60 秒，这里留出余量。
const RELOAD_TIMEOUT: Duration = Duration::from_secs(90);
/// 写入配置文件的服务器名的长度上限。
const NAME_MAX_CHARS: usize = 64;
/// 只在运行时登记的服务器名的长度上限，足以容纳 `plugin:插件名:服务器名`。
const DYNAMIC_NAME_MAX_CHARS: usize = 160;

type Reply<T> = oneshot::Sender<Result<T, McpError>>;

/// 连接任务和监视任务需要告诉登记表的事情。
pub(crate) enum ServerEvent {
    /// 服务器报告工具清单发生了变化。
    ToolsChanged { server: String },
    /// 服务循环结束，连接已经不在了。`generation` 用来区分同一个服务器的多次连接。
    Closed { server: String, generation: u64 },
    /// 一次连接尝试有了结果。`reply` 是等待这个结果的调用方。
    Established {
        server: String,
        generation: u64,
        result: Result<Arc<Connected>, ConnectFailure>,
        reply: Option<Reply<McpServerStatus>>,
    },
    /// 重新取得了工具清单。
    ToolsUpdated {
        server: String,
        generation: u64,
        tools: Result<Vec<McpToolInfo>, String>,
    },
}

enum Command {
    Servers(Reply<Vec<McpServerStatus>>),
    /// 项目本地级的服务器在用户级状态文件里的目录键。
    LocalProjectKey(Reply<String>),
    /// 写入配置。回复说明写入之前是否已有同名服务器。
    Add(McpAddRequest, Reply<bool>),
    Remove(String, Option<McpScope>, Reply<McpRemovedServer>),
    Connect(String, Reply<McpServerStatus>),
    ConnectPlugin(String, Reply<McpServerStatus>),
    Disconnect(String, Reply<McpServerStatus>),
    DisconnectAll(Reply<usize>),
    /// 重新读取配置，让作用域内的连接与配置一致。回复这次重载的安排，由
    /// 调用方在登记任务之外等待各台服务器的连接结果。
    Reload {
        scopes: ReloadScopes,
        reply: Reply<Reloaded>,
    },
    /// 会话切换了工作目录：项目级的配置改从新的目录读取，让全部连接与新配置一致。
    /// 回复这次重载的安排。
    SwitchDirectory {
        directory: PathBuf,
        trusted: bool,
        reply: Reply<Reloaded>,
    },
    Tools(Reply<Vec<McpToolInfo>>),
    /// 重新读取一台服务器的工具清单。
    RefreshTools {
        server: String,
        reply: Reply<Vec<McpToolInfo>>,
    },
    /// 取得一台已连接服务器的句柄，供列出或读取资源。
    Resource {
        server: String,
        reply: Reply<Arc<Connected>>,
    },
    CallTool {
        server: String,
        tool: String,
        reply: Reply<Arc<Connected>>,
    },
    /// `mcp_tool` 型 Hook 发起的调用。与 [`Command::CallTool`] 的区别在于失败的原因
    /// 区分得更好，见 [`McpToolHookError`]。
    HookCall {
        server: String,
        tool: String,
        reply: Reply<Result<Arc<Connected>, McpToolHookError>>,
    },
    Elicitations(Reply<Vec<McpElicitation>>),
}

/// 工具运行时里的登记和它对应的工具清单。
struct Registered {
    tool_set: Option<ToolSet>,
    tools: Vec<McpToolInfo>,
}

/// 已完成握手的服务器。
pub(crate) struct Connected {
    /// 建立这条连接所用的配置。
    entry: McpServerEntry,
    /// 连接和最近一次取得的工具清单。
    linked: Linked,
    /// 工具运行时里的登记；刷新工具清单时整体替换。
    registered: Mutex<Registered>,
}

impl Connected {
    /// 登记工具。登记失败时连接随之作废，所以不留下没有工具的连接。
    fn link(
        linked: Linked,
        entry: McpServerEntry,
        runtime: Arc<ToolRuntimeService>,
        discovery: Arc<ToolSessionDiscoveryService>,
        scope: &ScopeKey,
        service: McpService,
        sessions: Arc<InFlightSessions>,
    ) -> Result<Arc<Self>, String> {
        let tools = linked.tools.clone();
        let tool_set = tools::register(
            runtime,
            discovery,
            scope,
            &entry.scope,
            &entry.name,
            &tools,
            service,
            sessions,
        )
        .map_err(|error| format!("the tools cannot be registered: {error}"))?;
        Ok(Arc::new(Self {
            entry,
            linked,
            registered: Mutex::new(Registered {
                tool_set: Some(tool_set),
                tools,
            }),
        }))
    }

    fn generation(&self) -> u64 {
        self.linked.generation()
    }

    /// 这台服务器当前提供的工具。
    fn tools(&self) -> Vec<McpToolInfo> {
        self.registered
            .lock()
            .map(|registered| registered.tools.clone())
            .unwrap_or_default()
    }

    fn has_tool(&self, tool: &str) -> bool {
        self.tools().iter().any(|item| item.name == tool)
    }

    /// 注销工具并断开连接。之后在途的调用会以连接已关闭结束。
    fn retire(&self) {
        if let Ok(mut registered) = self.registered.lock() {
            registered.tool_set = None;
        }
        self.linked.connection.close();
    }
}

enum Slot {
    /// 正在为这份配置建立连接，登记任务的代号用于识别过期的连接结果。
    /// 携带完整条目：既用于识别同一份配置的重复重载，也保留来源归属。
    Connecting(u64, Arc<McpServerEntry>),
    Connected(Arc<Connected>),
    Failed(String),
}

/// 一次重载涉及的作用域。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReloadScopes {
    /// 只处理用户级的服务器。
    User,
    /// 只处理项目级和项目本地的服务器。
    Project,
    /// 处理全部作用域的服务器。
    All,
}

impl ReloadScopes {
    /// `scope` 这个作用域的服务器是否在重载范围内。项目级的配置有两处：
    /// 项目根目录的 `.mcp.json` 和项目本地的设置文件。
    fn includes(self, scope: McpScope) -> bool {
        match self {
            Self::All => true,
            Self::Project => matches!(scope, McpScope::Project | McpScope::Local),
            Self::User => scope == McpScope::User,
        }
    }
}

/// 登记任务对一次重载的安排。登记任务不能在处理请求时等待自己的连接结果，
/// 所以把等待句柄交给调用方。
struct Reloaded {
    /// 应当连接、并且连接所用的配置没有变化，因此保持不动的服务器数。
    kept: usize,
    /// 本次发起了（重新）连接的服务器，以及等待它们各自结果的接收端。
    pending: Vec<(String, oneshot::Receiver<Result<McpServerStatus, McpError>>)>,
    /// 连接之前就已确定失败的服务器及原因：配置不合法，或者缺少认证。
    failures: Vec<(String, String)>,
}

/// 一次重载的结果，对应 `server.reload` 里 `mcp` 类型的那一项。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct McpReloaded {
    /// 刷新成功的服务器数：重新连接成功的，加上配置未变而保持连接的。
    pub refreshed: u64,
    /// 刷新失败的服务器数。
    pub failed: u64,
    /// 失败的服务器及原因。
    pub errors: Vec<String>,
}

/// 启动登记表所需的依赖。
pub(crate) struct RegistryOptions {
    pub receipts: Option<Arc<dyn receipts::ReceiptJournal>>,
    /// 配置的读取与写入。
    pub store: Arc<dyn ConfigStore>,
    /// MCP 工具登记到的工具运行时。
    pub runtime: Arc<ToolRuntimeService>,
    /// 运行时的登记入口，工具经它声明自己可延迟加载。
    pub discovery: Arc<ToolSessionDiscoveryService>,
    /// 工具登记所在的作用域，由宿主签发。
    pub scope: ScopeKey,
    /// 子进程的工作目录。
    pub directory: Arc<Path>,
    /// 启动 stdio 服务器的端口，由宿主提供。
    pub launcher: Arc<dyn McpStdioLauncher>,
    /// 发起 `mcp.elicitation` 和 `mcp.elicitation_result` 两个挂点、发布通知事件
    /// （问询的两个事件和工具列表变化的事件）时使用的上下文。
    pub hooks: Context,
}

/// 进程内的入口。请求经消息交给登记任务。
pub(crate) struct Registry {
    receipts: Option<Arc<dyn receipts::ReceiptJournal>>,
    tx: mpsc::Sender<Command>,
    elicitations: Arc<ElicitationRegistry>,
    /// 已连接的服务器和各自的工具数，供同步读取。
    overview: Arc<std::sync::RwLock<BTreeMap<String, usize>>>,
}

struct Actor {
    store: Arc<dyn ConfigStore>,
    runtime: Arc<ToolRuntimeService>,
    discovery: Arc<ToolSessionDiscoveryService>,
    scope: ScopeKey,
    directory: Arc<Path>,
    launcher: Arc<dyn McpStdioLauncher>,
    events: mpsc::UnboundedSender<ServerEvent>,
    /// 当前目录是否受信任。不受信任的目录里，项目级的服务器不自动连接。
    directory_trusted: bool,
    /// 发布工具列表变化事件时使用的上下文。
    context: Context,
    elicitations: Arc<ElicitationRegistry>,
    /// 各台服务器上正在执行的工具调用所属的会话。
    sessions: Arc<InFlightSessions>,
    service: McpService,
    slots: BTreeMap<String, Slot>,
    generation: u64,
    overview: Arc<std::sync::RwLock<BTreeMap<String, usize>>>,
}

/// 启动登记表，返回登记表的入口和登记任务的将来。入口同时实现了
/// [`McpBackend`] 和 [`McpToolHookExecutor`]，调用方按需要把它发布成相应的服务。
pub(crate) fn launch(
    options: RegistryOptions,
) -> (Arc<Registry>, impl Future<Output = ()> + Send + 'static) {
    let (tx, commands) = mpsc::channel::<Command>(64);
    let (events, notifications) = mpsc::unbounded_channel::<ServerEvent>();
    let sessions: Arc<InFlightSessions> = Arc::default();
    let workspace = options.directory.to_string_lossy().into_owned();
    let context = options.hooks.clone();
    let elicitations = ElicitationRegistry::new(options.hooks, Arc::clone(&sessions), workspace);
    let overview = Arc::new(std::sync::RwLock::new(BTreeMap::new()));
    let registry = Arc::new(Registry {
        receipts: options.receipts,
        tx,
        elicitations: Arc::clone(&elicitations),
        overview: Arc::clone(&overview),
    });
    if let Some(journal) = &registry.receipts {
        journal.attach(receipts::ReceiptClient(Arc::downgrade(&registry)));
    }
    let service = McpService::from_arc(Arc::clone(&registry) as Arc<dyn McpBackend>);
    let actor = Actor {
        store: options.store,
        runtime: options.runtime,
        discovery: options.discovery,
        scope: options.scope,
        directory: options.directory,
        launcher: options.launcher,
        events,
        // 启动时按服务的工作目录读取配置，这个目录没有信任状态，按受信任处理。
        directory_trusted: true,
        context,
        elicitations,
        sessions,
        service: service.clone(),
        slots: BTreeMap::new(),
        generation: 0,
        overview,
    };
    (registry, actor.run(commands, notifications))
}

impl Registry {
    /// 登记表作为 MCP 服务的入口。
    pub(crate) fn service(self: &Arc<Self>) -> McpService {
        McpService::from_arc(Arc::clone(self) as Arc<dyn McpBackend>)
    }

    /// 登记表作为 `mcp_tool` 型 Hook 的执行入口。
    pub(crate) fn hook_executor(self: &Arc<Self>) -> Arc<dyn McpToolHookExecutor> {
        let registry: Arc<Registry> = Arc::clone(self);
        registry
    }

    /// 重新读取配置并让 `scopes` 范围内的连接与之一致，等待发起的（重新）
    /// 连接结束后返回结果。连接的握手本身有上限，这里的等待只是兜底。
    pub(crate) async fn reload(&self, scopes: ReloadScopes) -> McpReloaded {
        let requested = self
            .request(|reply| Command::Reload { scopes, reply })
            .await;
        settle_reload(requested, "reloaded").await
    }

    /// 会话切换工作目录之后调用：项目级的配置改从 `directory` 读取，让全部连接与新
    /// 目录下的配置一致，并等待发起的（重新）连接结束。
    ///
    /// `directory` 受信任时，新目录里项目级的服务器按审批设置自动连接；不受信任时
    /// 不自动连接，要等用户显式连接。
    pub(crate) async fn switch_directory(&self, directory: PathBuf, trusted: bool) -> McpReloaded {
        let requested = self.request_switch(directory, trusted).await;
        settle_reload(requested, "switched").await
    }

    /// 请求登记任务更换配置目录；返回这次重载的安排，由调用方决定是否等待各台
    /// 服务器的连接结果。
    async fn request_switch(
        &self,
        directory: PathBuf,
        trusted: bool,
    ) -> Result<Reloaded, McpError> {
        self.request(|reply| Command::SwitchDirectory {
            directory,
            trusted,
            reply,
        })
        .await
    }
}

/// 等待一次重载（或目录切换）发起的连接结束，整理成对外的结果。
async fn settle_reload(requested: Result<Reloaded, McpError>, action: &str) -> McpReloaded {
    let reloaded = match requested {
        Ok(reloaded) => reloaded,
        Err(error) => {
            return McpReloaded {
                failed: 1,
                errors: vec![format!("MCP configuration could not be {action}: {error}")],
                ..McpReloaded::default()
            };
        }
    };
    let mut result = McpReloaded {
        refreshed: u64::try_from(reloaded.kept).unwrap_or(u64::MAX),
        failed: u64::try_from(reloaded.failures.len()).unwrap_or(u64::MAX),
        errors: reloaded
            .failures
            .into_iter()
            .map(|(name, reason)| format!("{name}: {reason}"))
            .collect(),
    };
    let deadline = tokio::time::Instant::now() + RELOAD_TIMEOUT;
    for (name, result_waiter) in reloaded.pending {
        let outcome = tokio::time::timeout_at(deadline, result_waiter).await;
        let failure = match outcome {
            // 连接失败不作为错误返回，而是体现在状态的 `failed` 和 `error` 里。
            Ok(Ok(Ok(status))) if status.state == McpServerState::Connected => None,
            Ok(Ok(Ok(status))) => Some(
                status
                    .error
                    .unwrap_or_else(|| "the server could not be connected".to_owned()),
            ),
            Ok(Ok(Err(error))) => Some(error.to_string()),
            // 登记任务已经不在运行，没有人会送回结果。
            Ok(Err(_dropped)) => {
                Some("the MCP registry stopped handling the connection".to_owned())
            }
            Err(_elapsed) => Some("the connection attempt did not finish in time".to_owned()),
        };
        if let Some(reason) = failure {
            result.failed = result.failed.saturating_add(1);
            result.errors.push(format!("{name}: {reason}"));
        } else {
            result.refreshed = result.refreshed.saturating_add(1);
        }
    }
    result
}

/// 两个路径是否指向同一个目录：只比较路径的各个部分，不访问文件系统。
fn same_directory(left: &Path, right: &Path) -> bool {
    left.components().eq(right.components())
}

impl Actor {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut notifications: mpsc::UnboundedReceiver<ServerEvent>,
    ) {
        self.connect_enabled().await;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => {
                        self.handle(command).await;
                        self.publish_overview();
                    }
                    None => break,
                },
                event = notifications.recv() => match event {
                    Some(event) => {
                        self.on_event(event).await;
                        self.publish_overview();
                    }
                    None => break,
                },
            }
        }
        let names: Vec<String> = self.slots.keys().cloned().collect();
        for name in names {
            self.tear_down(&name);
        }
        self.publish_overview();
    }

    /// 按当前的连接状态刷新供同步读取的摘要。连接和工具清单变化后都会经过这里。
    fn publish_overview(&self) {
        let overview: BTreeMap<String, usize> = self
            .slots
            .iter()
            .filter_map(|(name, slot)| match slot {
                Slot::Connected(connected) => Some((name.clone(), connected.tools().len())),
                _ => None,
            })
            .collect();
        if let Ok(mut current) = self.overview.write() {
            *current = overview;
        }
    }

    /// 回复调用方之前先刷新摘要。调用方拿到回复后常常立即同步读取已连接服务器
    /// 的摘要（例如组装请求的上下文），它必须已经反映这次操作的结果，不能等
    /// 登记任务处理完当前这条消息之后再更新。
    fn reply<T>(&self, reply: Reply<T>, value: Result<T, McpError>) {
        self.publish_overview();
        deliver(reply, value);
    }

    /// 启动时连接所有决策链放行的服务器。
    async fn connect_enabled(&mut self) {
        let loaded = match self.store.load().await {
            Ok(loaded) => loaded,
            Err(error) => {
                agent_telemetry::event!(Warn, "MCP configuration cannot be read at startup");
                tracing::warn!(error = %error, "MCP configuration cannot be read at startup");
                return;
            }
        };
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        for entry in merged.servers.into_values() {
            if matches!(decision::decide(&entry, &loaded.policy), Verdict::Connect) {
                self.start_connect(entry, None);
            }
        }
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::Servers(reply) => {
                let statuses = self.statuses().await;
                self.reply(reply, statuses);
            }
            Command::LocalProjectKey(reply) => {
                // 更换目录时存储与这里同时更新，所以这里的工作目录就是存储使用的目录。
                let key = crate::store::display_path(&self.directory);
                self.reply(reply, Ok(key));
            }
            Command::Add(request, reply) => {
                let existed = self.add(request).await;
                self.reply(reply, existed);
            }
            Command::Remove(name, scope, reply) => {
                let removed = self.remove(&name, scope).await;
                self.reply(reply, removed);
            }
            Command::Connect(name, reply) => self.request_connect(name, reply).await,
            Command::ConnectPlugin(name, reply) => {
                self.request_plugin_connection(name, reply).await
            }
            Command::Disconnect(name, reply) => {
                let status = self.disconnect(&name).await;
                self.reply(reply, status);
            }
            Command::DisconnectAll(reply) => {
                let names: Vec<String> = self
                    .slots
                    .iter()
                    .filter(|(_, slot)| matches!(slot, Slot::Connected(_)))
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in &names {
                    if self.tear_down(name) {
                        self.tools_changed(name, 0);
                    }
                }
                self.reply(reply, Ok(names.len()));
            }
            Command::Reload { scopes, reply } => {
                let reloaded = self.reload(scopes).await;
                self.reply(reply, reloaded);
            }
            Command::SwitchDirectory {
                directory,
                trusted,
                reply,
            } => {
                let reloaded = self.switch_directory(directory, trusted).await;
                self.reply(reply, reloaded);
            }
            Command::Tools(reply) => {
                let mut tools: Vec<McpToolInfo> = self
                    .slots
                    .values()
                    .filter_map(|slot| match slot {
                        Slot::Connected(connected) => Some(connected.tools()),
                        _ => None,
                    })
                    .flatten()
                    .collect();
                tools.sort_by(|left, right| {
                    (&left.server, &left.name).cmp(&(&right.server, &right.name))
                });
                self.reply(reply, Ok(tools));
            }
            Command::RefreshTools { server, reply } => {
                let Some(Slot::Connected(connected)) = self.slots.get(&server) else {
                    deliver(reply, Err(McpError::NotConnected { server }));
                    return;
                };
                let peer = connected.linked.connection.peer.clone();
                let entry = connected.entry.clone();
                let generation = connected.generation();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let tools = connection::list_tools(&peer, &entry).await;
                    let listed = tools.clone();
                    if events
                        .send(ServerEvent::ToolsUpdated {
                            server: server.clone(),
                            generation,
                            tools,
                        })
                        .is_err()
                    {
                        agent_telemetry::event!(Debug, "the MCP registry is no longer listening");
                        tracing::debug!("the MCP registry is no longer listening");
                    }
                    deliver(
                        reply,
                        listed.map_err(|message| McpError::ListFailed(server, message)),
                    );
                });
            }
            Command::Resource { server, reply } => {
                let result = match self.slots.get(&server) {
                    Some(Slot::Connected(connected)) => Ok(Arc::clone(connected)),
                    _ => Err(McpError::NotConnected {
                        server: server.clone(),
                    }),
                };
                deliver(reply, result);
            }
            Command::CallTool {
                server,
                tool,
                reply,
            } => {
                let result = match self.slots.get(&server) {
                    Some(Slot::Connected(connected)) if connected.has_tool(&tool) => {
                        Ok(Arc::clone(connected))
                    }
                    Some(Slot::Connected(_)) => Err(McpError::ToolNotFound {
                        server: server.clone(),
                        tool,
                    }),
                    _ => Err(McpError::NotConnected {
                        server: server.clone(),
                    }),
                };
                self.reply(reply, result);
            }
            Command::HookCall {
                server,
                tool,
                reply,
            } => {
                // 已连接的服务器在连接之前已经通过策略、项目审批和启停列表，所以
                // 这里只需要区分三种情况：没有连接、工具被配置禁用、服务器不提供。
                let result = match self.slots.get(&server) {
                    Some(Slot::Connected(connected)) => {
                        if connected
                            .entry
                            .tool_override(&tool)
                            .is_some_and(|item| !item.enabled)
                        {
                            Err(McpToolHookError::Denied(server.clone(), tool))
                        } else if connected.has_tool(&tool) {
                            Ok(Arc::clone(connected))
                        } else {
                            Err(McpToolHookError::ToolNotFound(server.clone(), tool))
                        }
                    }
                    _ => Err(McpToolHookError::ServerNotConnected(server.clone())),
                };
                self.reply(reply, Ok(result));
            }
            Command::Elicitations(reply) => {
                let elicitations = self.elicitations.list();
                self.reply(reply, Ok(elicitations));
            }
        }
    }

    async fn on_event(&mut self, event: ServerEvent) {
        match event {
            ServerEvent::Established {
                server,
                generation,
                result,
                reply,
            } => {
                // 连接期间又发生了断开或重新连接时，这次结果已经过期；连接随句柄释放而回收。
                if !self.is_current(&server, generation) {
                    return;
                }
                match result {
                    Ok(connected) => {
                        // 握手完成，工具已经登记：这台服务器提供的工具列表有了变化。
                        let tool_count = connected.tools().len();
                        self.slots
                            .insert(server.clone(), Slot::Connected(connected));
                        self.tools_changed(&server, tool_count);
                    }
                    Err(failure) => {
                        // 原因里可能带有服务器标准错误的片段，只保存在状态里，不写进日志。
                        agent_telemetry::event!(Warn, "an MCP server could not be connected");
                        tracing::warn!(server = %server, "an MCP server could not be connected");
                        self.slots
                            .insert(server.clone(), Slot::Failed(failure.to_string()));
                    }
                }
                if let Some(reply) = reply {
                    self.reply(reply, self.status_of(&server).await);
                }
            }
            ServerEvent::Closed { server, generation } => {
                if !self.is_current(&server, generation) {
                    return;
                }
                self.elicitations.cancel_server(&server);
                // 连接意外中断：已经登记的工具随之注销。
                let was_connected = matches!(self.slots.remove(&server), Some(Slot::Connected(_)));
                self.slots.insert(
                    server.clone(),
                    Slot::Failed("the connection was closed".to_owned()),
                );
                if was_connected {
                    self.tools_changed(&server, 0);
                }
            }
            ServerEvent::ToolsChanged { server } => {
                let Some(Slot::Connected(connected)) = self.slots.get(&server) else {
                    return;
                };
                let peer = connected.linked.connection.peer.clone();
                let entry = connected.entry.clone();
                let generation = connected.generation();
                let events = self.events.clone();
                tokio::spawn(async move {
                    let tools = connection::list_tools(&peer, &entry).await;
                    if events
                        .send(ServerEvent::ToolsUpdated {
                            server,
                            generation,
                            tools,
                        })
                        .is_err()
                    {
                        agent_telemetry::event!(Debug, "the MCP registry is no longer listening");
                        tracing::debug!("the MCP registry is no longer listening");
                    }
                });
            }
            ServerEvent::ToolsUpdated {
                server,
                generation,
                tools,
            } => {
                let Some(Slot::Connected(connected)) = self.slots.get(&server) else {
                    return;
                };
                if connected.generation() != generation {
                    return;
                }
                let tools = match tools {
                    Ok(tools) => tools,
                    Err(error) => {
                        agent_telemetry::event!(Warn, "the MCP tool list cannot be refreshed");
                        tracing::warn!(server = %server, error = %error, "the MCP tool list cannot be refreshed");
                        return;
                    }
                };
                // Identical refreshes must not briefly publish two registrations
                // while the previous tool set is retired by the tool runtime.
                if connected
                    .registered
                    .lock()
                    .is_ok_and(|current| same_tools(&current.tools, &tools))
                {
                    return;
                }
                let registered = tools::register(
                    Arc::clone(&self.runtime),
                    Arc::clone(&self.discovery),
                    &self.scope,
                    &connected.entry.scope,
                    &server,
                    &tools,
                    self.service.clone(),
                    Arc::clone(&self.sessions),
                );
                match registered {
                    Ok(tool_set) => {
                        let tool_count = tools.len();
                        // 先放上新登记再撤下旧登记，模型一侧不会看到工具消失的空档。
                        let changed = connected.registered.lock().ok().map(|mut current| {
                            let changed = !same_tools(&current.tools, &tools);
                            current.tool_set = Some(tool_set);
                            current.tools = tools;
                            changed
                        });
                        if changed == Some(true) {
                            self.tools_changed(&server, tool_count);
                        }
                    }
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "the refreshed MCP tools cannot be registered",
                        );
                        tracing::warn!(server = %server, error = %error, "the refreshed MCP tools cannot be registered");
                    }
                }
            }
        }
    }

    /// 登记表里记着的连接是否正是事件所说的那一条。
    fn is_current(&self, server: &str, generation: u64) -> bool {
        match self.slots.get(server) {
            Some(Slot::Connecting(current, _)) => *current == generation,
            Some(Slot::Connected(connected)) => connected.generation() == generation,
            _ => false,
        }
    }

    async fn statuses(&self) -> Result<Vec<McpServerStatus>, McpError> {
        let loaded = self.store.load().await?;
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let mut statuses: Vec<McpServerStatus> = merged
            .servers
            .values()
            .map(|entry| self.status(entry, decision::decide(entry, &loaded.policy)))
            .collect();
        statuses.extend(
            merged
                .invalid
                .iter()
                .map(|(name, invalid)| McpServerStatus {
                    name: name.clone(),
                    state: McpServerState::Failed,
                    error: Some(format!("invalid configuration: {}", invalid.reason)),
                    scope: invalid.scope,
                    origin: invalid.origin,
                    transport: None,
                    config_path: invalid.config_path.clone(),
                    tools: Vec::new(),
                    authenticated: None,
                    capabilities: McpCapabilities::default(),
                }),
        );
        statuses.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(statuses)
    }

    async fn status_of(&self, name: &str) -> Result<McpServerStatus, McpError> {
        let loaded = self.store.load().await?;
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let Some(entry) = merged.servers.get(name) else {
            return Err(McpError::NotFound(name.to_owned()));
        };
        Ok(self.status(entry, decision::decide(entry, &loaded.policy)))
    }

    fn status(&self, entry: &McpServerEntry, verdict: Verdict) -> McpServerStatus {
        let (state, error, tools, capabilities) = match verdict {
            Verdict::Connect => match self.slots.get(&entry.name) {
                Some(Slot::Connected(connected)) => (
                    McpServerState::Connected,
                    None,
                    connected.tools(),
                    connected.linked.capabilities,
                ),
                Some(Slot::Failed(error)) => (
                    McpServerState::Failed,
                    Some(error.clone()),
                    Vec::new(),
                    McpCapabilities::default(),
                ),
                // 尚未连接或正在连接：对外都表现为没有启用。
                _ => (
                    McpServerState::Disabled,
                    None,
                    Vec::new(),
                    McpCapabilities::default(),
                ),
            },
            Verdict::Disabled(reason) => (
                McpServerState::Disabled,
                Some(reason),
                Vec::new(),
                McpCapabilities::default(),
            ),
            Verdict::Pending => (
                McpServerState::Pending,
                None,
                Vec::new(),
                McpCapabilities::default(),
            ),
            Verdict::Denied(reason) => (
                McpServerState::Disabled,
                Some(reason),
                Vec::new(),
                McpCapabilities::default(),
            ),
        };
        let (state, error) = if entry.needs_auth && state != McpServerState::Connected {
            (
                McpServerState::NeedsAuth,
                Some("the server requires authentication that is not configured".to_owned()),
            )
        } else {
            (state, error)
        };
        McpServerStatus {
            name: entry.name.clone(),
            state,
            error,
            scope: entry.scope,
            origin: entry.origin,
            transport: Some(entry.transport.transport()),
            config_path: entry.config_path.clone(),
            tools,
            authenticated: authenticated(entry),
            capabilities,
        }
    }

    /// 启用一台服务器并开始连接它。连接完成后由调用方收到它的状态。
    async fn request_connect(&mut self, name: String, reply: Reply<McpServerStatus>) {
        let entry = match self.enable(&name).await {
            Ok(entry) => entry,
            Err(error) => {
                self.reply(reply, Err(error));
                return;
            }
        };
        if entry.needs_auth {
            self.reply(reply, self.status_of(&name).await);
            return;
        }
        self.start_connect(entry, Some(reply));
    }

    /// Registration is not user approval. Only connect the registered origin
    /// if it survived precedence/deduplication and existing policy allows it.
    async fn request_plugin_connection(&mut self, name: String, reply: Reply<McpServerStatus>) {
        let loaded = match self.store.load().await {
            Ok(loaded) => loaded,
            Err(error) => {
                self.reply(reply, Err(error));
                return;
            }
        };
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let Some(entry) = merged
            .servers
            .get(&name)
            .filter(|entry| entry.origin == Some(McpConfigOrigin::Plugin))
        else {
            self.reply(
                reply,
                Ok(McpServerStatus {
                    name,
                    state: McpServerState::Disabled,
                    scope: McpScope::Dynamic,
                    origin: Some(McpConfigOrigin::Plugin),
                    error: Some(
                        "plugin MCP registration is hidden by source precedence".to_owned(),
                    ),
                    transport: None,
                    config_path: None,
                    tools: Vec::new(),
                    authenticated: None,
                    capabilities: McpCapabilities::default(),
                }),
            );
            return;
        };
        let verdict = decision::decide(entry, &loaded.policy);
        if verdict == Verdict::Connect && !entry.needs_auth {
            self.start_connect(entry.clone(), Some(reply));
        } else {
            self.reply(reply, Ok(self.status(entry, verdict)));
        }
    }

    /// 用户显式连接一台服务器意味着启用它：停用的从停用列表里移除，等待审批的
    /// 记为已批准。策略拒绝的服务器不能通过这一步启用。
    async fn enable(&mut self, name: &str) -> Result<McpServerEntry, McpError> {
        let loaded = self.store.load().await?;
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let Some(entry) = merged.servers.get(name) else {
            return Err(McpError::NotFound(name.to_owned()));
        };
        let mut lists: Vec<(ListKey, BTreeSet<String>)> = Vec::new();
        match decision::decide(entry, &loaded.policy) {
            Verdict::Connect => return Ok(entry.clone()),
            Verdict::Denied(reason) => return Err(McpError::PermissionDenied(reason)),
            Verdict::Pending => {
                let mut approved = loaded.policy.approved_project.clone();
                approved.insert(name.to_owned());
                lists.push((ListKey::ApprovedProject, approved));
            }
            Verdict::Disabled(_) if entry.declared_enabled == Some(false) => {
                let mut enabled = loaded.policy.enabled.clone();
                enabled.insert(name.to_owned());
                lists.push((ListKey::Enabled, enabled));
            }
            Verdict::Disabled(_) => {
                let mut disabled = loaded.policy.disabled.clone();
                disabled.remove(name);
                lists.push((ListKey::Disabled, disabled));
            }
        }
        for (key, values) in lists {
            let values: Vec<String> = values.into_iter().collect();
            self.store
                .set_list(WritableScope::Local, key, &values)
                .await?;
        }
        // Updating settings awaits I/O. Do not connect a replacement that
        // appeared under the same name, or a server that is now policy-denied.
        let loaded = self.store.load().await?;
        let mut merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        decision::after_enable(entry, merged.servers.remove(name), &loaded.policy)
    }

    fn start_connect(&mut self, entry: McpServerEntry, reply: Option<Reply<McpServerStatus>>) {
        let name = entry.name.clone();
        self.tear_down(&name);
        self.generation += 1;
        let generation = self.generation;
        self.slots.insert(
            name.clone(),
            Slot::Connecting(generation, Arc::new(entry.clone())),
        );
        let link = Link {
            server: name.clone(),
            generation,
            events: self.events.clone(),
            elicitations: Arc::clone(&self.elicitations),
            directory: Arc::clone(&self.directory),
            launcher: Arc::clone(&self.launcher),
        };
        let runtime = Arc::clone(&self.runtime);
        let discovery = Arc::clone(&self.discovery);
        let scope = self.scope.clone();
        let service = self.service.clone();
        let events = self.events.clone();
        let sessions = Arc::clone(&self.sessions);
        tokio::spawn(async move {
            let result = match connection::connect(&entry, &link).await {
                Ok(linked) => {
                    Connected::link(linked, entry, runtime, discovery, &scope, service, sessions)
                        .map_err(|message| ConnectFailure {
                            message,
                            stderr_tail: String::new(),
                        })
                }
                Err(failure) => Err(failure),
            };
            if events
                .send(ServerEvent::Established {
                    server: name,
                    generation,
                    result,
                    reply,
                })
                .is_err()
            {
                agent_telemetry::event!(Debug, "the MCP registry is no longer listening");
                tracing::debug!("the MCP registry is no longer listening");
            }
        });
    }

    /// 停止使用一台服务器的连接：注销它的工具并断开连接。返回断开之前它是否已经
    /// 连接，也就是是否注销了工具。
    fn tear_down(&mut self, name: &str) -> bool {
        match self.slots.remove(name) {
            Some(Slot::Connected(connected)) => {
                connected.retire();
                true
            }
            _ => false,
        }
    }

    /// 停止使用一台已经不再应当提供工具的服务器：断开、移除或者重新加载后不再启用。
    /// 断开之前它已经连接时，工具随之注销，为此发布工具列表变化的事件。
    fn drop_server(&mut self, name: &str) {
        if self.tear_down(name) {
            self.tools_changed(name, 0);
        }
    }

    /// 发布工具列表变化的事件：一台服务器提供的工具列表变了，客户端据此刷新可用的
    /// 工具。连接是整个进程共用的，事件不属于某个会话，归属服务的工作目录。
    fn tools_changed(&self, server: &str, tool_count: usize) {
        let workspace = self.directory.to_string_lossy().into_owned();
        events::publish::<ToolsChangedEvent>(
            &self.context,
            None,
            Some(&workspace),
            ToolsChanged {
                server_name: server.to_owned(),
                tool_count,
            },
        );
    }

    /// 发布配置变化的事件：一台持久保存的服务器被添加或删除，客户端据此刷新
    /// 配置的显示。与工具列表的变化一样，事件不属于某个会话，归属服务的工作目录。
    fn config_changed(&self, action: ConfigChangeAction, name: &str, scope: Option<McpScope>) {
        let workspace = self.directory.to_string_lossy().into_owned();
        events::publish::<ConfigChangedEvent>(
            &self.context,
            None,
            Some(&workspace),
            ConfigChanged {
                action,
                name: name.to_owned(),
                scope: scope.map(|scope| scope.as_str().to_owned()),
            },
        );
    }

    /// 会话切换工作目录：项目级的配置改从 `directory` 读取，然后按新目录下的配置重载
    /// 全部作用域的连接。新目录与当前目录相同时只更新信任状态，不更换来源目录。
    async fn switch_directory(
        &mut self,
        directory: PathBuf,
        trusted: bool,
    ) -> Result<Reloaded, McpError> {
        let unchanged =
            same_directory(&directory, &self.directory) && self.directory_trusted == trusted;
        self.directory_trusted = trusted;
        if unchanged {
            // 目录和信任状态都没有变化：不重新加载，否则会打断正在建立的连接。
            return Ok(Reloaded {
                kept: 0,
                pending: Vec::new(),
                failures: Vec::new(),
            });
        }
        if !same_directory(&directory, &self.directory) {
            self.store.set_directory(directory.clone());
            self.directory = Arc::from(directory);
        }
        self.reload(ReloadScopes::All).await
    }

    /// 重新读取配置，让 `scopes` 范围内的连接与当前的配置和策略一致：
    ///
    /// - 配置里已经没有这台服务器时断开它；
    /// - 应当连接、但尚未连接，或者连接所用的配置已经变化的服务器重新连接；
    /// - 应当连接、并且连接所用的配置没有变化的服务器保持不动，不重启进程；
    /// - 不再应当连接的服务器（被停用、拒绝或撤回批准）断开连接。
    ///
    /// 只能在登记任务里调用：它可能发起连接，连接的结果要等登记任务处理
    /// 后续事件时才产生。
    async fn reload(&mut self, scopes: ReloadScopes) -> Result<Reloaded, McpError> {
        let loaded = self.store.load().await?;
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let mut reloaded = Reloaded {
            kept: 0,
            pending: Vec::new(),
            failures: Vec::new(),
        };

        // 配置不合法的服务器没有可用的配置，无法连接；已有的连接是基于旧
        // 的配置建立的，一并撤下，避免继续按已经不成立的配置运行。
        for (name, invalid) in &merged.invalid {
            if scopes.includes(invalid.scope) {
                self.drop_server(name);
                reloaded.failures.push((
                    name.clone(),
                    format!("invalid configuration: {}", invalid.reason),
                ));
            }
        }
        // 连接还在，但配置里已经没有这台服务器：它被移除了。连接是基于旧的
        // 配置建立的，留着它会让一台已经不存在的服务器继续提供工具。
        let stale: Vec<String> = self
            .slots
            .keys()
            .filter(|name| {
                !merged.servers.contains_key(*name) && !merged.invalid.contains_key(*name)
            })
            .cloned()
            .collect();
        for name in stale {
            self.drop_server(&name);
        }

        for entry in merged.servers.values() {
            if !scopes.includes(entry.scope) {
                continue;
            }
            match decision::decide(entry, &loaded.policy) {
                Verdict::Connect if entry.needs_auth => {
                    self.drop_server(&entry.name);
                    reloaded.failures.push((
                        entry.name.clone(),
                        "the server requires authentication that is not configured".to_owned(),
                    ));
                }
                Verdict::Connect => {
                    // 当前目录不受信任时，不自动连接这个目录里配置的服务器：它们会
                    // 启动本机的进程。已经连接的保持不动，用户可以显式连接。
                    if !self.directory_trusted
                        && matches!(entry.scope, McpScope::Project | McpScope::Local)
                    {
                        continue;
                    }
                    let unchanged = matches!(
                        self.slots.get(&entry.name),
                        Some(Slot::Connected(connected)) if connected.entry == *entry
                    );
                    if unchanged {
                        reloaded.kept += 1;
                        continue;
                    }
                    // 这份配置的连接已经在建立中：重新加载不打断它，等它的结果。
                    if matches!(
                        self.slots.get(&entry.name),
                        Some(Slot::Connecting(_, connecting)) if connecting.as_ref() == entry
                    ) {
                        continue;
                    }
                    let (reply, result) = oneshot::channel();
                    self.start_connect(entry.clone(), Some(reply));
                    reloaded.pending.push((entry.name.clone(), result));
                }
                Verdict::Disabled(_) | Verdict::Denied(_) | Verdict::Pending => {
                    self.drop_server(&entry.name);
                }
            }
        }
        Ok(reloaded)
    }

    /// 写入一台服务器的配置，回复写入之前是否已有同名服务器。连接由调用方在
    /// 收到回复后另行发起：登记任务不能在这里等待自己的连接结果。
    async fn add(&mut self, request: McpAddRequest) -> Result<bool, McpError> {
        let name = request.name.clone();
        check_name(&name, request.persist)?;
        let raw = match request.source {
            McpAddSource::Market { .. } => {
                return Err(McpError::Unsupported(
                    "installing from the market is not available; pass the full configuration with source \"config\""
                        .to_owned(),
                ));
            }
            McpAddSource::Config {
                transport,
                tool_overrides,
            } => {
                let mut raw = serde_json::to_value(&transport)
                    .map_err(|error| McpError::Invalid(error.to_string()))?;
                if !tool_overrides.is_empty() {
                    let overrides = serde_json::to_value(&tool_overrides)
                        .map_err(|error| McpError::Invalid(error.to_string()))?;
                    if let Some(fields) = raw.as_object_mut() {
                        fields.insert("tools".to_owned(), overrides);
                    }
                }
                raw
            }
        };
        if !request.persist {
            self.store.add_dynamic(&name, raw);
            return Ok(false);
        }
        let scope = request.scope.unwrap_or(McpScope::Project);
        let writable = WritableScope::try_from(scope)?;
        let loaded = self.store.load().await?;
        let existed = loaded
            .sources
            .iter()
            .any(|source| source.scope == scope && source.servers.contains_key(&name));
        if existed && !request.overwrite {
            return Err(McpError::AlreadyExists(format!(
                "MCP server {name} already exists and isOverWrite is false"
            )));
        }
        self.store.set_server(writable, &name, Some(&raw)).await?;
        // 配置文件有了变化：告诉订阅了配置变化的客户端。只登记在会话内存里的
        // 服务器不改动配置文件，在上面返回时不发布。
        self.config_changed(ConfigChangeAction::Added, &name, Some(scope));
        Ok(existed)
    }

    async fn remove(
        &mut self,
        name: &str,
        scope: Option<McpScope>,
    ) -> Result<McpRemovedServer, McpError> {
        if scope == Some(McpScope::Dynamic) && self.store.remove_plugin_registration(name) {
            let plugin_slot = match self.slots.get(name) {
                Some(Slot::Connecting(_, connecting)) => {
                    connecting.origin == Some(McpConfigOrigin::Plugin)
                }
                Some(Slot::Connected(connected)) => {
                    connected.entry.origin == Some(McpConfigOrigin::Plugin)
                }
                _ => false,
            };
            if plugin_slot {
                self.drop_server(name);
            }
            return Ok(McpRemovedServer {
                name: name.to_owned(),
                scope: McpScope::Dynamic,
                config_path: None,
            });
        }
        let loaded = self.store.load().await?;
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let from_source = |source: &config::SourceServers| McpRemovedServer {
            name: name.to_owned(),
            scope: source.scope,
            config_path: source.config_path.clone(),
        };
        // OpenCode is an origin selector. Stored entries keep their actual project/user scope.
        let selected = match scope {
            Some(McpScope::OpenCode) => loaded
                .compat_sources
                .iter()
                .find(|source| source.servers.contains_key(name))
                .map(|source| (from_source(source), true)),
            Some(scope) => loaded
                .sources
                .iter()
                .rev()
                .find(|source| source.scope == scope && source.servers.contains_key(name))
                .map(|source| (from_source(source), false))
                .or_else(|| {
                    loaded
                        .compat_sources
                        .iter()
                        .find(|source| source.scope == scope && source.servers.contains_key(name))
                        .map(|source| (from_source(source), true))
                }),
            None => merged
                .servers
                .get(name)
                .map(|entry| {
                    let removed = McpRemovedServer {
                        name: entry.name.clone(),
                        scope: entry.scope,
                        config_path: entry.config_path.clone(),
                    };
                    let compat = entry.origin == Some(McpConfigOrigin::OpenCode);
                    (removed, compat)
                })
                .or_else(|| {
                    merged.invalid.get(name).map(|invalid| {
                        let removed = McpRemovedServer {
                            name: name.to_owned(),
                            scope: invalid.scope,
                            config_path: invalid.config_path.clone(),
                        };
                        let compat = invalid.origin == Some(McpConfigOrigin::OpenCode);
                        (removed, compat)
                    })
                }),
        }
        .ok_or_else(|| McpError::NotFound(name.to_owned()))?;
        let (removed, is_compat) = selected;
        if is_compat {
            if merged
                .servers
                .get(name)
                .is_some_and(|entry| entry.origin != Some(McpConfigOrigin::OpenCode))
            {
                return Err(McpError::Conflict("a native MCP server uses this name; the compatibility entry is already shadowed".to_owned()));
            }
            let mut disabled = loaded.policy.disabled.clone();
            disabled.insert(name.to_owned());
            self.store
                .set_list(
                    WritableScope::Local,
                    ListKey::Disabled,
                    &disabled.into_iter().collect::<Vec<_>>(),
                )
                .await?;
        } else {
            match removed.scope {
                McpScope::Dynamic => {
                    if merged
                        .servers
                        .get(name)
                        .is_some_and(|entry| entry.origin == Some(McpConfigOrigin::Plugin))
                    {
                        self.store.remove_plugin_registration(name);
                    } else {
                        self.store.remove_dynamic(name);
                    }
                }
                McpScope::OpenCode | McpScope::Enterprise | McpScope::Additional => {
                    return Err(McpError::Unsupported(format!(
                        "MCP servers in scope \"{}\" cannot be removed here",
                        removed.scope.as_str()
                    )));
                }
                _ => {
                    let writable = WritableScope::try_from(removed.scope)?;
                    self.store.set_server(writable, name, None).await?;
                }
            }
        }
        // 到这里配置文件已经改好：条目被删除，或者兼容来源的条目被记为停用。只登记
        // 在内存里的服务器不涉及配置文件，不发布。
        if removed.scope != McpScope::Dynamic {
            self.config_changed(ConfigChangeAction::Removed, name, Some(removed.scope));
        }
        self.drop_server(name);
        Ok(removed)
    }

    /// 断开同时表示停用：下次启动时不再自动连接。等待审批的项目级服务器记为
    /// 已拒绝，其余记入停用列表。
    async fn disconnect(&mut self, name: &str) -> Result<McpServerStatus, McpError> {
        let loaded = self.store.load().await?;
        let merged = config::merge_with_compat(&loaded.sources, &loaded.compat_sources);
        let entry = merged
            .servers
            .get(name)
            .ok_or_else(|| McpError::NotFound(name.to_owned()))?;
        let verdict = decision::decide(entry, &loaded.policy);
        self.drop_server(name);
        let list = match verdict {
            Verdict::Pending => {
                let mut rejected = loaded.policy.rejected_project.clone();
                rejected.insert(name.to_owned());
                Some((ListKey::RejectedProject, rejected))
            }
            Verdict::Connect => {
                let mut disabled = loaded.policy.disabled.clone();
                disabled.insert(name.to_owned());
                Some((ListKey::Disabled, disabled))
            }
            Verdict::Disabled(_) | Verdict::Denied(_) => None,
        };
        if let Some((key, values)) = list {
            let values: Vec<String> = values.into_iter().collect();
            if let Err(error) = self
                .store
                .set_list(WritableScope::Local, key, &values)
                .await
            {
                agent_telemetry::event!(Warn, "the disabled list cannot be updated");
                tracing::warn!(error = %error, "the disabled list cannot be updated");
            }
        }
        self.status_of(name).await
    }
}

/// 两份工具清单是否提供同一组工具：只比较工具名，不比较顺序和说明。
fn same_tools(left: &[McpToolInfo], right: &[McpToolInfo]) -> bool {
    fn names(tools: &[McpToolInfo]) -> Vec<&str> {
        let mut names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        names.sort_unstable();
        names
    }
    names(left) == names(right)
}

/// 远端服务器是否带有凭据；本地子进程没有这个概念。
fn authenticated(entry: &McpServerEntry) -> Option<bool> {
    match &entry.transport {
        mcp_contracts::McpTransportConfig::Stdio { .. } => None,
        mcp_contracts::McpTransportConfig::Http { headers, .. }
        | mcp_contracts::McpTransportConfig::Sse { headers, .. }
        | mcp_contracts::McpTransportConfig::Ws { headers, .. } => Some(
            headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("authorization")),
        ),
    }
}

/// 服务器名的规则。写入配置文件的服务器只接受字母、数字、`-` 和 `_`。只在
/// 运行时登记的服务器还可以带冒号，名称也可以更长：插件携带的服务器用
/// `plugin:插件名:服务器名` 标明来源。
fn check_name(name: &str, persisted: bool) -> Result<(), McpError> {
    let is_allowed = |byte: u8| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') || (byte == b':' && !persisted)
    };
    let limit = if persisted {
        NAME_MAX_CHARS
    } else {
        DYNAMIC_NAME_MAX_CHARS
    };
    let valid = !name.is_empty() && name.len() <= limit && name.bytes().all(is_allowed);
    if valid {
        Ok(())
    } else if persisted {
        Err(McpError::Invalid(
            "the server name must be 1 to 64 letters, digits, '-' or '_'".to_owned(),
        ))
    } else {
        Err(McpError::Invalid(
            "the server name must be 1 to 160 letters, digits, '-', '_' or ':'".to_owned(),
        ))
    }
}

fn deliver<T>(reply: Reply<T>, value: Result<T, McpError>) {
    if reply.send(value).is_err() {
        agent_telemetry::event!(Debug, "the caller of an MCP operation is no longer waiting");
        tracing::debug!("the caller of an MCP operation is no longer waiting");
    }
}

/// 把传输层或服务器的错误转成给调用方看的一句话。
fn describe(error: ServiceError) -> String {
    match error {
        ServiceError::TransportClosed => "the connection to the server was closed".to_owned(),
        other => other.to_string(),
    }
}

impl McpBackend for Registry {
    fn connected_servers(&self) -> Vec<McpServerSummary> {
        let overview = self.overview.read().map(|overview| overview.clone());
        match overview {
            Ok(overview) => overview
                .into_iter()
                .map(|(name, tool_count)| McpServerSummary { name, tool_count })
                .collect(),
            // 锁被破坏时按没有服务器处理；下一次状态变化会重新写入。
            Err(poisoned) => {
                drop(poisoned);
                Vec::new()
            }
        }
    }

    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        Box::pin(self.request(Command::Servers))
    }
    fn switch_directory(&self, directory: PathBuf) -> McpFuture<'_, ()> {
        // 接口的调用方不等待连接结果：连接在后台完成，状态随事件更新。
        Box::pin(async move { self.request_switch(directory, true).await.map(|_| ()) })
    }

    fn add(&self, request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        let name = request.name.clone();
        let plugin = !request.persist && crate::store::plugin_registration(&name);
        Box::pin(async move {
            let existed = self.request(|reply| Command::Add(request, reply)).await?;
            let status = if plugin {
                self.request(move |reply| Command::ConnectPlugin(name, reply))
                    .await?
            } else {
                self.connect(&name).await?
            };
            Ok(McpAddOutcome { status, existed })
        })
    }

    fn remove(&self, name: &str, scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        // 借用的参数先转成拥有所有权的值，返回的将来只借用登记表本身。
        let name = name.to_owned();
        Box::pin(self.request(move |reply| Command::Remove(name, scope, reply)))
    }

    fn local_project_key(&self) -> McpFuture<'_, Option<String>> {
        Box::pin(async move { self.request(Command::LocalProjectKey).await.map(Some) })
    }

    fn connect(&self, name: &str) -> McpFuture<'_, McpServerStatus> {
        let name = name.to_owned();
        Box::pin(self.request(move |reply| Command::Connect(name, reply)))
    }

    fn disconnect(&self, name: &str) -> McpFuture<'_, McpServerStatus> {
        let name = name.to_owned();
        Box::pin(self.request(move |reply| Command::Disconnect(name, reply)))
    }

    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        Box::pin(self.request(Command::DisconnectAll))
    }

    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(self.request(Command::Tools))
    }

    fn refresh_tools(&self, server: &str) -> McpFuture<'_, Vec<McpToolInfo>> {
        let server = server.to_owned();
        Box::pin(self.request(move |reply| Command::RefreshTools { server, reply }))
    }

    fn list_resources(&self, server: &str) -> McpFuture<'_, Vec<McpResourceInfo>> {
        let server = server.to_owned();
        Box::pin(async move {
            let connected = self
                .request(|reply| Command::Resource {
                    server: server.clone(),
                    reply,
                })
                .await?;
            if !connected.linked.capabilities.resources {
                return Ok(Vec::new());
            }
            connection::list_resources(&connected.linked.connection.peer, &server)
                .await
                .map_err(|message| McpError::ListFailed(server, message))
        })
    }

    fn read_resource(&self, server: &str, uri: &str) -> McpFuture<'_, McpReadResult> {
        let server = server.to_owned();
        let uri = uri.to_owned();
        Box::pin(async move {
            let connected = self
                .request(|reply| Command::Resource {
                    server: server.clone(),
                    reply,
                })
                .await?;
            if !connected.linked.capabilities.resources {
                return Err(McpError::ResourcesUnsupported(server));
            }
            connection::read_resource(&connected.linked.connection.peer, &uri)
                .await
                .map_err(|message| McpError::ResourceCall {
                    server,
                    uri,
                    message,
                })
        })
    }

    fn call_tool(
        &self,
        server: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> McpFuture<'_, McpToolResult> {
        let server = server.to_owned();
        let tool = tool.to_owned();
        Box::pin(async move {
            let connected = self
                .request(|reply| Command::CallTool {
                    server: server.clone(),
                    tool: tool.clone(),
                    reply,
                })
                .await?;
            // 配置里的 `timeout` 是单次工具调用的上限。
            let limit = call_limit(&connected, None);
            call_connected(connected, &tool, arguments, limit, self.receipts.as_deref()).await
        })
    }

    fn elicitations(&self) -> McpFuture<'_, Vec<McpElicitation>> {
        Box::pin(self.request(Command::Elicitations))
    }

    fn reply_elicitation(
        &self,
        server: &str,
        elicitation_id: Option<&str>,
        action: ElicitationAction,
        content: Option<serde_json::Value>,
    ) -> McpFuture<'_, ()> {
        let server = server.to_owned();
        let elicitation_id = elicitation_id.map(str::to_owned);
        Box::pin(async move {
            self.elicitations
                .reply(&server, elicitation_id.as_deref(), action, content)
        })
    }
}

impl Registry {
    async fn request<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> Result<T, McpError> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(make(tx))
            .await
            .map_err(|_| McpError::Unavailable("the MCP registry is not running".to_owned()))?;
        rx.await.map_err(|_| {
            McpError::Unavailable("the MCP registry stopped handling the request".to_owned())
        })?
    }
}

/// 把 `rmcp` 的结果转成契约里的类型。
impl McpToolHookExecutor for Registry {
    fn execute<'a>(
        &'a self,
        request: McpToolHookRequest,
    ) -> McpToolHookFuture<'a, Result<McpToolHookOutput, McpToolHookError>> {
        Box::pin(async move {
            // 只使用已有的连接：服务器没有连接时立即返回，不等待也不发起连接。
            let connected = self
                .request(|reply| Command::HookCall {
                    server: request.server.clone(),
                    tool: request.tool.clone(),
                    reply,
                })
                .await
                .map_err(|error| McpToolHookError::Execution(error.to_string()))??;
            if request.cancellation.is_cancelled() {
                return Err(McpToolHookError::Cancelled);
            }
            // 调用期间这台服务器发起的问询归属于调用方的会话。
            let _session = self
                .elicitations
                .sessions()
                .enter(&request.server, request.session_id.clone());
            let limit = call_limit(&connected, Some(request.deadline));
            let call = call_connected(connected, &request.tool, request.arguments, limit, None);
            tokio::select! {
                biased;
                _ = request.cancellation.cancelled() => Err(McpToolHookError::Cancelled),
                result = call => match result {
                    Ok(result) => Ok(McpToolHookOutput {
                        content: serde_json::to_value(&result.content)
                            .unwrap_or(serde_json::Value::Null),
                        structured: result.structured,
                        is_error: result.is_error,
                    }),
                    Err(McpError::Timeout) => Err(McpToolHookError::Timeout),
                    Err(error) => Err(McpToolHookError::Execution(error.to_string())),
                },
            }
        })
    }
}

/// 一次调用最晚结束的时间：服务器配置的单次调用时限，给出了 `until` 时不晚于它。
fn call_limit(connected: &Connected, until: Option<Instant>) -> tokio::time::Instant {
    let configured = Instant::now()
        + Duration::from_millis(
            connected
                .entry
                .call_timeout_ms
                .unwrap_or(DEFAULT_CALL_TIMEOUT_MS),
        );
    tokio::time::Instant::from_std(until.map_or(configured, |until| until.min(configured)))
}

/// 在一条已经建立的连接上调用工具，超过 `limit` 时以超时结束。
async fn call_connected(
    connected: Arc<Connected>,
    tool: &str,
    arguments: serde_json::Value,
    limit: tokio::time::Instant,
    journal: Option<&dyn receipts::ReceiptJournal>,
) -> Result<McpToolResult, McpError> {
    let meta = journal
        .map(|j| receipts::metadata(j, &connected, tool, &arguments))
        .transpose()?
        .flatten();
    let Some(arguments) = arguments.as_object().cloned() else {
        return Err(McpError::Invalid(
            "tool arguments must be an object".to_owned(),
        ));
    };
    let mut params = CallToolRequestParams::default();
    params.name = tool.to_owned().into();
    params.arguments = Some(arguments);
    params.meta = meta;
    let outcome =
        tokio::time::timeout_at(limit, connected.linked.connection.peer.call_tool(params)).await;
    match outcome {
        Err(_elapsed) => Err(McpError::Timeout),
        Ok(Err(error)) => Err(McpError::ToolCall {
            server: connected.entry.name.clone(),
            tool: tool.to_owned(),
            message: describe(error),
        }),
        Ok(Ok(result)) => Ok(convert(result)),
    }
}

fn convert(result: CallToolResult) -> McpToolResult {
    let content = result
        .content
        .into_iter()
        .map(|block| match block {
            ContentBlock::Text(text) => McpContent::Text { text: text.text },
            ContentBlock::Image(image) => McpContent::Image {
                data: image.data,
                mime_type: image.mime_type,
            },
            ContentBlock::Audio(audio) => McpContent::Audio {
                data: audio.data,
                mime_type: audio.mime_type,
            },
            ContentBlock::Resource(embedded) => match embedded.resource {
                ResourceContents::TextResourceContents {
                    uri,
                    mime_type,
                    text,
                    ..
                } => McpContent::Resource {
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
                } => McpContent::Resource {
                    uri,
                    mime_type,
                    text: None,
                    blob: Some(blob),
                },
                // `ResourceContents` 可能增加新的种类；无法识别的内容以占位表示。
                _ => McpContent::Other(serde_json::Value::String(
                    "an unsupported resource".to_owned(),
                )),
            },
            // `ContentBlock` 可能增加新的种类；无法识别的内容块以占位表示，不丢失其余内容。
            _ => McpContent::Other(serde_json::Value::String(
                "an unsupported content block".to_owned(),
            )),
        })
        .collect();
    McpToolResult {
        content,
        structured: result.structured_content,
        is_error: result.is_error.unwrap_or(false),
    }
}
