//! 按目录管理语言服务器，并向 `LSP` 工具提供 [`LanguageService`]。
//!
//! 每个工作目录有独立的服务器实例和已打开文件记录，目录之间不共享进程。服务器
//! 在第一次被需要时启动；启动在锁之外进行，同一台服务器的并发请求等待同一次
//! 启动。启动失败的实例被丢弃，下一次请求重试，连续失败超过上限后不再启动。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use language_service_contracts::{
    CallEdge, CallHierarchyItem, Hover, LanguageFuture, LanguageService, LspPosition, LspResult,
    ServerDefinition, ServerId, ServerLauncher, ServerRequest, Symbol, SymbolLocation,
};
use tokio::sync::{Mutex, Notify};

use crate::server::{Server, extension_of, uri_of};

/// 握手超时的默认值；服务器定义里的 `startupTimeout` 可以覆盖。
pub(crate) const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
/// 一台服务器连续失败多少次后不再启动。
pub(crate) const MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// 失败记录保留的时间；超过之后重新计数。
pub(crate) const FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

/// 一台服务器在一个目录里的状态。
enum Slot {
    /// 正在启动；并发的请求在它结束前等待。带上启动前已有的连续失败次数，
    // 因为启动期间原来的 `Failed` 记录已经被这一格替换。
    Starting {
        notify: Arc<tokio::sync::Notify>,
        previous_failures: u32,
    },
    /// 握手完成，可以处理请求。
    Running(Arc<Server>),
    /// 最近一次启动失败。连续失败次数达到上限后不再启动。
    Failed { count: u32, at: Instant },
}

/// 一次启动的结果，写回目录表后唤醒等待者。
type LaunchOutcome = Result<Arc<Server>, String>;
/// 一个工作目录下的服务器与已打开文件。
struct Directory {
    servers: HashMap<String, Slot>,
    /// 已打开文件的 URI 到负责它的服务器名。
    opened: HashMap<String, String>,
    /// 登记的先后，用来决定超过上限时先移除哪个目录。
    sequence: u64,
}

impl Directory {
    fn new(sequence: u64) -> Self {
        Self {
            servers: HashMap::new(),
            opened: HashMap::new(),
            sequence,
        }
    }
}

/// 一台服务器的定义与它的身份。
#[derive(Clone)]
pub(crate) struct KnownServer {
    pub(crate) id: ServerId,
    pub(crate) definition: ServerDefinition,
}

/// 一个目录的语言服务汇总状态，对应 `lsp.updated` 的四种取值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Initialized,
    Reinitializing,
    Shutdown,
    Failed,
}

/// 状态变化的去向。
pub(crate) trait StatusSink: Send + Sync + 'static {
    fn status(&self, workspace: &Path, status: Status, error: Option<&str>);
}

/// 运行上限。测试可以调小以便触发。
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) max_directories: usize,
    pub(crate) max_consecutive_failures: u32,
    pub(crate) failure_cooldown: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_directories: 16,
            max_consecutive_failures: MAX_CONSECUTIVE_FAILURES,
            failure_cooldown: FAILURE_COOLDOWN,
        }
    }
}

/// 按目录管理服务器的宿主。克隆之间共享同一张目录表。
#[derive(Clone)]
pub(crate) struct Host {
    shared: Arc<Shared>,
}

/// 宿主在克隆之间共享的状态。
struct Shared {
    launcher: Arc<dyn ServerLauncher>,
    /// 扩展名（小写、带前导的点）到认领它的服务器；同一扩展名取先登记的。
    routes: BTreeMap<String, KnownServer>,
    status: Arc<dyn StatusSink>,
    limits: Limits,
    directories: Mutex<HashMap<PathBuf, Directory>>,
    /// 下一个目录的登记序号。
    next_sequence: AtomicU64,
}

impl Host {
    /// 用一份服务器清单创建宿主。
    pub(crate) fn new(
        launcher: Arc<dyn ServerLauncher>,
        servers: &[KnownServer],
        status: Arc<dyn StatusSink>,
        limits: Limits,
    ) -> Self {
        let mut routes = BTreeMap::new();
        for server in servers {
            for extension in server.definition.extension_to_language.keys() {
                let extension = extension.to_ascii_lowercase();
                routes.entry(extension).or_insert_with(|| server.clone());
            }
        }
        Self {
            shared: Arc::new(Shared {
                launcher,
                routes,
                status,
                limits,
                directories: Mutex::new(HashMap::new()),
                next_sequence: AtomicU64::new(0),
            }),
        }
    }

    /// 登记一个工作目录；重复登记没有效果。超过目录数量上限时，先移除最早
    /// 登记的目录并关闭它的服务器。
    pub(crate) async fn register(&self, directory: &Path) {
        let evicted = {
            let mut directories = self.shared.directories.lock().await;
            if directories.contains_key(directory) {
                return;
            }
            let evicted = if directories.len() >= self.shared.limits.max_directories {
                let oldest = directories
                    .iter()
                    .min_by_key(|(_, state)| state.sequence)
                    .map(|(path, _)| path.clone());
                oldest.and_then(|oldest| directories.remove(&oldest).map(|state| (oldest, state)))
            } else {
                None
            };
            let sequence = self
                .shared
                .next_sequence
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            directories.insert(directory.to_path_buf(), Directory::new(sequence));
            evicted
        };
        // 进程的关闭在锁外进行，不阻塞其他目录的请求。
        if let Some((path, state)) = evicted {
            self.close(&path, &state).await;
        }
    }

    /// 关闭全部目录的服务器；宿主退出时调用。
    pub(crate) async fn shutdown(&self) {
        let removed: Vec<(PathBuf, Directory)> = {
            let mut directories = self.shared.directories.lock().await;
            std::mem::take(&mut *directories).into_iter().collect()
        };
        for (path, directory) in removed {
            self.close(&path, &directory).await;
        }
    }

    /// 请求涉及的文件属于哪个已登记的目录；取包含它的最长匹配。
    async fn directory_of(&self, path: &Path) -> Option<PathBuf> {
        let directories = self.shared.directories.lock().await;
        directories
            .keys()
            .filter(|directory| path.starts_with(directory))
            .max_by_key(|directory| directory.components().count())
            .cloned()
    }

    /// 这类文件由哪台服务器负责。
    fn route(&self, path: &Path) -> Option<KnownServer> {
        self.shared.routes.get(&extension_of(path)).cloned()
    }

    /// 让 `known` 在 `directory` 里进入运行状态。并发调用共享同一次启动：第一个
    /// 请求启动服务器，其余请求等到启动结束后读取状态。
    async fn ensure(&self, directory: &Path, known: &KnownServer) -> Result<Arc<Server>, String> {
        loop {
            enum Step {
                Launch,
                Wait(Arc<Notify>),
                Done(Result<Arc<Server>, String>),
            }
            let step = {
                let mut directories = self.shared.directories.lock().await;
                let Some(state) = directories.get_mut(directory) else {
                    return Err(UNREGISTERED.to_owned());
                };
                match state.servers.entry(known.id.server.clone()) {
                    std::collections::hash_map::Entry::Occupied(mut entry) => match entry.get_mut()
                    {
                        Slot::Running(server) => Step::Done(Ok(Arc::clone(server))),
                        // 取走通知句柄的共享引用，等锁释放后再开始等待。启动者写回状态
                        // 之前会先替换这一格并唤醒，这个句柄指向的仍是同一个通知对象。
                        Slot::Starting { notify, .. } => Step::Wait(Arc::clone(notify)),
                        Slot::Failed { count, at } => {
                            let count = *count;
                            if count >= self.shared.limits.max_consecutive_failures
                                && at.elapsed() < self.shared.limits.failure_cooldown
                            {
                                Step::Done(Err(EXHAUSTED.to_owned()))
                            } else {
                                entry.insert(Slot::Starting {
                                    notify: Arc::default(),
                                    previous_failures: count,
                                });
                                Step::Launch
                            }
                        }
                    },
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(Slot::Starting {
                            notify: Arc::default(),
                            previous_failures: 0,
                        });
                        Step::Launch
                    }
                }
            };
            match step {
                Step::Done(result) => return result,
                Step::Wait(notify) => {
                    // 先登记等待，再看一眼状态。启动者在这两步之间完成了唤醒，这里的
                    // 等待会立即返回；还没完成，就等到启动结束再读状态。
                    let notified = notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if self.is_starting(directory, known).await {
                        notified.await;
                    }
                    // 启动已结束，回到开头读取结果。
                }
                // 握手在锁外进行，不阻塞其他目录的请求。
                Step::Launch => {
                    return self
                        .settle(directory, known, self.launch(directory, known).await)
                        .await;
                }
            }
        }
    }

    /// 这台服务器是否仍在启动中。
    async fn is_starting(&self, directory: &Path, known: &KnownServer) -> bool {
        self.shared
            .directories
            .lock()
            .await
            .get(directory)
            .and_then(|state| state.servers.get(&known.id.server))
            .is_some_and(|slot| matches!(slot, Slot::Starting { .. }))
    }

    /// 启动一台服务器并完成握手。
    async fn launch(&self, directory: &Path, known: &KnownServer) -> LaunchOutcome {
        let request = ServerRequest {
            id: known.id.clone(),
            definition: known.definition.clone(),
            directory: directory.to_path_buf(),
        };
        let mut process = self
            .shared
            .launcher
            .launch(&request)
            .await
            .map_err(|error| error.message)?;
        let Some(pipes) = process.take_pipes() else {
            return Err("the language server process has no usable pipes".to_owned());
        };
        let timeout = known.definition.startup_timeout(DEFAULT_STARTUP_TIMEOUT);
        let connection = crate::client::Connection::new(pipes.stdin, pipes.stdout);
        let outcome = Server::initialize(
            connection,
            directory,
            known.definition.initialization_options.clone(),
            timeout,
            Arc::new(known.definition.extension_to_language.clone()),
            process,
            known.id.server.clone(),
        )
        .await;
        // 握手失败时由 `initialize` 结束进程；这里只把结果交给调用方。
        outcome.map(Arc::new)
    }

    /// 把一次启动的结果写回目录表，唤醒等待者，并上报状态。
    async fn settle(
        &self,
        directory: &Path,
        known: &KnownServer,
        outcome: LaunchOutcome,
    ) -> Result<Arc<Server>, String> {
        // 锁内一次完成：取出启动期间的状态、写入新状态。
        enum Written {
            Running(Arc<Server>, Option<Arc<Notify>>),
            Failed(String, u32, Option<Arc<Notify>>),
            /// 目录在启动期间被移除。
            Orphaned(LaunchOutcome),
        }
        let written = match self.shared.directories.lock().await.get_mut(directory) {
            None => Written::Orphaned(outcome),
            Some(state) => {
                let (notify, previous_failures) = match state.servers.remove(&known.id.server) {
                    Some(Slot::Starting {
                        notify,
                        previous_failures,
                    }) => (Some(notify), previous_failures),
                    _ => (None, 0),
                };
                match outcome {
                    Ok(server) => {
                        state
                            .servers
                            .insert(known.id.server.clone(), Slot::Running(Arc::clone(&server)));
                        Written::Running(server, notify)
                    }
                    Err(error) => {
                        state.servers.insert(
                            known.id.server.clone(),
                            Slot::Failed {
                                count: previous_failures.saturating_add(1),
                                at: Instant::now(),
                            },
                        );
                        Written::Failed(error, previous_failures.saturating_add(1), notify)
                    }
                }
            }
        };
        match written {
            Written::Running(server, notify) => {
                if let Some(notify) = notify {
                    notify.notify_waiters();
                }
                self.shared
                    .status
                    .status(directory, Status::Initialized, None);
                Ok(server)
            }
            Written::Failed(error, _count, notify) => {
                if let Some(notify) = notify {
                    notify.notify_waiters();
                }
                self.shared
                    .status
                    .status(directory, Status::Failed, Some(&error));
                Err(error)
            }
            // 目录已经移除：关闭刚启动的服务器，不让它成为孤儿进程。
            Written::Orphaned(outcome) => {
                if let Ok(server) = outcome {
                    server.shutdown().await;
                }
                Err(UNREGISTERED.to_owned())
            }
        }
    }

    /// 关闭一个目录里的全部服务器，并上报 `shutdown`。进程的关闭在锁外进行。
    async fn close(&self, path: &Path, directory: &Directory) {
        let servers: Vec<Arc<Server>> = directory
            .servers
            .values()
            .filter_map(|slot| match slot {
                Slot::Running(server) => Some(Arc::clone(server)),
                _ => None,
            })
            .collect();
        // 启动中的服务器同样算这个目录有内容；唤醒它的等待者，它们醒来后重读
        // 状态，发现目录已移除而返回。
        let starting = directory
            .servers
            .values()
            .filter_map(|slot| match slot {
                Slot::Starting { notify, .. } => Some(Arc::clone(notify)),
                _ => None,
            })
            .collect::<Vec<_>>();
        for notify in starting {
            notify.notify_waiters();
        }
        let occupied = !directory.servers.is_empty();
        for server in servers {
            server.shutdown().await;
        }
        if occupied {
            self.shared.status.status(path, Status::Shutdown, None);
        }
    }
}

impl LanguageService for Host {
    /// 是否有服务器可以处理 `path`。文件按扩展名查路由；目录没有扩展名，
    /// 只要它已登记且路由表里有服务器，工作区查询就能按需启动一台。
    fn is_connected<'a>(&'a self, path: &'a Path) -> LanguageFuture<'a, bool> {
        Box::pin(async move {
            if self.directory_of(path).await.is_none() {
                return false;
            }
            // 目录不以扩展名区分语言：有任一服务器可用就算已连接。
            let is_directory = path.is_dir() || (path.extension().is_none() && !path.is_file());
            if is_directory {
                return !self.shared.routes.is_empty();
            }
            self.route(path).is_some()
        })
    }

    fn definition<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        self.locate("textDocument/definition", path, position)
    }

    fn references<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        self.locate("textDocument/references", path, position)
    }

    fn implementation<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        self.locate("textDocument/implementation", path, position)
    }

    fn hover<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Hover>> {
        Box::pin(async move {
            match self.opened_server(path).await {
                Some(Ok(server)) => Some(server.hover(path, position).await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            }
        })
    }

    fn document_symbols<'a>(
        &'a self,
        path: &'a Path,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>> {
        Box::pin(async move {
            match self.opened_server(path).await {
                Some(Ok(server)) => Some(server.document_symbols(path).await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            }
        })
    }

    fn workspace_symbols<'a>(
        &'a self,
        directory: &'a Path,
        query: &'a str,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>> {
        Box::pin(async move {
            // 工作区符号查询不针对某个文件：优先用目录里已在运行的服务器，
            // 否则按需启动路由表里的第一台。
            match self.any_server(directory).await {
                Some(Ok(server)) => Some(server.workspace_symbols(query).await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            }
        })
    }

    fn call_hierarchy_prepare<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<CallHierarchyItem>>> {
        Box::pin(async move {
            match self.opened_server(path).await {
                Some(Ok(server)) => Some(server.prepare(path, position).await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            }
        })
    }

    fn incoming_calls<'a>(
        &'a self,
        item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        self.calls("callHierarchy/incomingCalls", item)
    }

    fn outgoing_calls<'a>(
        &'a self,
        item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        self.calls("callHierarchy/outgoingCalls", item)
    }

    /// 写工具修改了文件：向已打开它的服务器发送内容变更和保存通知。文件没有在
    /// 任何服务器上打开时什么也不做，也不会为了同步而启动服务器。
    fn did_change<'a>(&'a self, path: &'a Path) -> LanguageFuture<'a, ()> {
        Box::pin(async move {
            let Some(directory) = self.directory_of(path).await else {
                return;
            };
            let Ok(uri) = uri_of(path) else {
                return;
            };
            let server = {
                let directories = self.shared.directories.lock().await;
                directories
                    .get(&directory)
                    .and_then(|state| state.opened.get(&uri))
                    .and_then(|owner| state_owner(&directories, &directory, owner))
            };
            let Some(server) = server else {
                return;
            };
            let Ok(text) = tokio::fs::read_to_string(path).await else {
                return;
            };
            // 变更与保存是通知性质的，失败只记录，不向写工具回传。
            if server.open_or_change(path, &text, true).await.is_err()
                || server.saved(path).await.is_err()
            {
                agent_telemetry::event!(
                    Debug,
                    "a document change could not be forwarded to the language server",
                );
                tracing::debug!("a document change could not be forwarded to the language server");
            }
        })
    }
}

/// 从目录表里找到负责某个已打开文件、并且正在运行的服务器。
fn state_owner(
    directories: &HashMap<PathBuf, Directory>,
    directory: &Path,
    owner: &str,
) -> Option<Arc<Server>> {
    directories
        .get(directory)
        .and_then(|state| match state.servers.get(owner) {
            Some(Slot::Running(server)) => Some(Arc::clone(server)),
            _ => None,
        })
}

impl Host {
    /// 带位置的定位请求：定义、引用、实现。
    fn locate<'a>(
        &'a self,
        method: &'static str,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        Box::pin(async move {
            match self.opened_server(path).await {
                Some(Ok(server)) => Some(server.locations(method, path, position).await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            }
        })
    }

    /// 调用层级的两种查询。条目自带文件路径，据此找到服务器。
    fn calls<'a>(
        &'a self,
        method: &'static str,
        item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        Box::pin(async move {
            match self.opened_server(&item.location.path).await {
                Some(Ok(server)) => Some(server.calls(method, item).await),
                Some(Err(error)) => Some(Err(error)),
                None => None,
            }
        })
    }

    /// 找到负责 `path` 的服务器，并确保文件已在服务器上打开。
    async fn opened_server(&self, path: &Path) -> LspResult<Arc<Server>> {
        let Some(directory) = self.directory_of(path).await else {
            return None;
        };
        let Some(known) = self.route(path) else {
            return None;
        };
        let server = match self.ensure(&directory, &known).await {
            Ok(server) => server,
            Err(error) => return Some(Err(error)),
        };
        let uri = match uri_of(path) {
            Ok(uri) => uri,
            Err(error) => return Some(Err(error)),
        };
        // 检查与登记在同一把锁内完成：同一文件的并发请求里只有第一个发送
        // 打开通知，其余直接复用。
        let unopened = {
            let mut directories = self.shared.directories.lock().await;
            let Some(state) = directories.get_mut(&directory) else {
                return Some(Err(UNREGISTERED.to_owned()));
            };
            let opened = state
                .opened
                .get(&uri)
                .is_some_and(|owner| owner == server.name());
            if !opened {
                state.opened.insert(uri.clone(), server.name().to_owned());
            }
            !opened
        };
        if !unopened {
            return Some(Ok(server));
        }
        let text = match tokio::fs::read_to_string(path).await {
            Ok(text) => text,
            Err(error) => {
                self.forget_open(&directory, &uri, server.name()).await;
                return Some(Err(format!(
                    "the file cannot be read to open it in the language server ({})",
                    error.kind()
                )));
            }
        };
        if let Err(error) = server.open_or_change(path, &text, false).await {
            self.forget_open(&directory, &uri, server.name()).await;
            return Some(Err(error));
        }
        Some(Ok(server))
    }

    /// 打开失败时撤销登记，下一次请求重新打开。
    async fn forget_open(&self, directory: &Path, uri: &str, owner: &str) {
        let mut directories = self.shared.directories.lock().await;
        if let Some(state) = directories.get_mut(directory)
            && state.opened.get(uri).is_some_and(|opened| opened == owner)
        {
            state.opened.remove(uri);
        }
    }

    /// 目录里可用于工作区查询的服务器：已在运行的优先；没有运行中的服务器时
    /// 按需启动路由表里的第一台。目录未登记或没有路由时返回空。
    async fn any_server(&self, directory: &Path) -> LspResult<Arc<Server>> {
        let running = self
            .shared
            .directories
            .lock()
            .await
            .get(directory)
            .and_then(|state| {
                state.servers.values().find_map(|slot| match slot {
                    Slot::Running(server) => Some(Arc::clone(server)),
                    _ => None,
                })
            });
        if let Some(server) = running {
            return Some(Ok(server));
        }
        let Some(known) = self.shared.routes.values().next().cloned() else {
            return None;
        };
        Some(self.ensure(directory, &known).await)
    }
}

/// 目录在启动期间被移除。
const UNREGISTERED: &str = "the workspace is no longer registered";
/// 连续失败次数达到上限。
const EXHAUSTED: &str = "the language server is not available";

#[cfg(test)]
#[path = "../tests/unit/host.rs"]
mod tests;
