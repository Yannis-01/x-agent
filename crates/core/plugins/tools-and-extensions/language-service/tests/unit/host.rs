//! 目录管理的单元测试：按需启动、并发请求共享一次启动、失败上限与冷却、
//! 目录之间的隔离、登记上限触发的逐出，以及写工具改写文件后的同步。

use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use language_service_contracts::{
    LanguageService, LspPosition, LspResult, ServerDefinition, ServerId, ServerLaunchError,
    ServerLaunchFuture, ServerLauncher, ServerProcess, ServerRequest, ServerStdioPipes,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

use super::{Host, KnownServer, Limits, Status, StatusSink};

const AT: LspPosition = LspPosition {
    line: 1,
    character: 2,
};

/// 测试持有的服务器端：读宿主发来的消息，写服务器的应答。
struct ServerEnd {
    reads: BufReader<DuplexStream>,
    writes: DuplexStream,
}

impl ServerEnd {
    /// 写出一条 framed 消息。
    async fn send(&mut self, message: &Value) {
        let body = serde_json::to_vec(message).expect("a JSON body");
        self.writes
            .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .await
            .expect("the pipe is open");
        self.writes
            .write_all(&body)
            .await
            .expect("the pipe is open");
    }

    /// 读出宿主发来的下一条消息。
    async fn next(&mut self) -> Value {
        let mut length = None;
        loop {
            let mut line = String::new();
            self.reads
                .read_line(&mut line)
                .await
                .expect("the pipe is open");
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
                && let Ok(parsed) = value.trim().parse::<usize>()
            {
                length = Some(parsed);
            }
        }
        let mut body = vec![0; length.expect("a content length")];
        self.reads
            .read_exact(&mut body)
            .await
            .expect("the pipe is open");
        serde_json::from_slice(&body).expect("a JSON body")
    }

    /// 完成握手：应答 `initialize`，然后读走 `initialized`。
    async fn shake_hands(&mut self) {
        let initialize = self.next().await;
        assert_eq!(initialize["method"], "initialize");
        self.send(&json!({
            "jsonrpc": "2.0", "id": initialize["id"],
            "result": { "capabilities": {} }
        }))
        .await;
        let initialized = self.next().await;
        assert_eq!(initialized["method"], "initialized");
    }

    /// 读走一条消息并断言它的方法。
    async fn expect(&mut self, method: &str) -> Value {
        let message = self.next().await;
        assert_eq!(message["method"], method, "{message}");
        message
    }
}

/// 一台假服务器的进程句柄；管道只能取出一次，关闭只计数。
struct FakeProcess {
    pipes: Option<ServerStdioPipes>,
    shutdowns: Arc<AtomicUsize>,
}

impl ServerProcess for FakeProcess {
    fn take_pipes(&mut self) -> Option<ServerStdioPipes> {
        self.pipes.take()
    }

    fn shutdown(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.shutdowns.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// 启动器把每次启动得到的服务器端交给测试；测试按启动顺序取用。
struct FakeLauncher {
    ends: Mutex<Vec<ServerEnd>>,
    shutdowns: Arc<AtomicUsize>,
    launches: Arc<AtomicUsize>,
    /// 这些插件名对应的服务器启动即失败。
    failing: Mutex<Vec<String>>,
}

impl ServerLauncher for FakeLauncher {
    fn launch(&self, request: &ServerRequest) -> ServerLaunchFuture<'_> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        if self.failing.lock().unwrap().contains(&request.id.plugin) {
            return Box::pin(async {
                Err(ServerLaunchError {
                    message: "the language server command was not found".to_owned(),
                })
            });
        }
        // 容量要放得下带全文的同步通知，否则宿主写消息时会等测试读取。
        let (client_writes, server_reads) = tokio::io::duplex(64 * 1024);
        let (server_writes, client_reads) = tokio::io::duplex(64 * 1024);
        self.ends.lock().unwrap().push(ServerEnd {
            reads: BufReader::new(server_reads),
            writes: server_writes,
        });
        let shutdowns = Arc::clone(&self.shutdowns);
        Box::pin(async move {
            Ok(Box::new(FakeProcess {
                pipes: Some(ServerStdioPipes {
                    stdin: Box::pin(client_writes),
                    stdout: Box::pin(client_reads),
                    stderr: None,
                }),
                shutdowns,
            }) as Box<dyn ServerProcess>)
        })
    }
}

/// 记录状态上报。
#[derive(Default)]
struct Recorded {
    statuses: Mutex<Vec<(PathBuf, Status, Option<String>)>>,
}

impl StatusSink for Recorded {
    fn status(&self, workspace: &Path, status: Status, error: Option<&str>) {
        self.statuses.lock().unwrap().push((
            workspace.to_path_buf(),
            status,
            error.map(str::to_owned),
        ));
    }
}

/// 一份测试用配置：`plugin/server` 认领 `.ext` 文件。
fn known(plugin: &str, server: &str, extension: &str) -> KnownServer {
    KnownServer {
        id: ServerId {
            plugin: plugin.to_owned(),
            server: server.to_owned(),
        },
        definition: ServerDefinition {
            command: "test-server".to_owned(),
            args: Vec::new(),
            extension_to_language: BTreeMap::from([(format!(".{extension}"), "rust".to_owned())]),
            env: BTreeMap::new(),
            initialization_options: None,
            startup_timeout: Some(500),
        },
    }
}

/// 一个搭好的宿主，连同它的启动器、状态记录和一个真实的工作目录。
struct Rig {
    host: Host,
    launcher: Arc<FakeLauncher>,
    statuses: Arc<Recorded>,
    _dir: tempfile::TempDir,
    dir: PathBuf,
}

impl Rig {
    /// 用给定的服务器清单和运行上限搭建宿主，并登记目录 `/work`。
    fn new(servers: &[KnownServer], limits: Limits) -> Self {
        let launcher = Arc::new(FakeLauncher {
            ends: Mutex::new(Vec::new()),
            shutdowns: Arc::new(AtomicUsize::new(0)),
            launches: Arc::new(AtomicUsize::new(0)),
            failing: Mutex::new(Vec::new()),
        });
        let statuses = Arc::new(Recorded::default());
        let host = Host::new(
            Arc::clone(&launcher) as Arc<dyn ServerLauncher>,
            servers,
            Arc::clone(&statuses) as Arc<dyn StatusSink>,
            limits,
        );
        let _dir = tempfile::tempdir().expect("a temporary directory");
        let dir = _dir.path().to_path_buf();
        Self {
            host,
            launcher,
            statuses,
            _dir,
            dir,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// 在工作目录里写一个文件。
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.file(name);
        std::fs::write(&path, text).expect("the file is written");
        path
    }

    /// 取走最早一次尚未取用的启动的服务器端。
    fn end(&self) -> ServerEnd {
        let mut ends = self.launcher.ends.lock().unwrap();
        if ends.is_empty() {
            panic!("no server was launched");
        }
        ends.remove(0)
    }

    fn launches(&self) -> usize {
        self.launcher.launches.load(Ordering::SeqCst)
    }

    fn shutdowns(&self) -> usize {
        self.launcher.shutdowns.load(Ordering::SeqCst)
    }
}

/// 取出一次失败请求的原因。
fn failure<T: std::fmt::Debug>(outcome: LspResult<T>) -> String {
    match outcome {
        Some(Err(error)) => error,
        Some(Ok(value)) => panic!("expected a failure, got {value:?}"),
        None => panic!("expected a failure, got no server"),
    }
}

/// 后台运行一次操作，驱动服务器完成握手，把操作和服务器端一起交还。
/// 操作的后续应答由调用方用服务器端完成。
async fn started<T, F>(rig: &Rig, asking: F) -> (tokio::task::JoinHandle<T>, ServerEnd)
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let asking = tokio::spawn(asking);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !rig.launcher.ends.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the server is launched");
    let mut end = rig.end();
    end.shake_hands().await;
    (asking, end)
}

#[tokio::test]
async fn a_request_starts_the_server_once_and_opens_the_file() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn main() {}\n");
    assert!(!rig.host.is_connected(&rig.file("notes.txt")).await);
    assert!(
        !rig.host
            .is_connected(Path::new("C:\\elsewhere\\lib.rs"))
            .await
    );
    assert!(rig.host.is_connected(&file).await);
    assert_eq!(rig.launches(), 0, "connecting does not start a process");

    let (hover, mut end) = started(&rig, {
        let host = rig.host.clone();
        let file = file.clone();
        async move { host.hover(&file, AT).await }
    })
    .await;
    assert_eq!(rig.launches(), 1);
    let opened = end.expect("textDocument/didOpen").await;
    assert_eq!(opened["params"]["textDocument"]["languageId"], "rust");
    let asking = end.expect("textDocument/hover").await;
    assert_eq!(asking["params"]["position"]["line"], 1);
    end.send(&json!({
        "jsonrpc": "2.0", "id": asking["id"],
        "result": { "contents": [{ "type": "markdown", "value": "fn main" }] }
    }))
    .await;
    assert_eq!(
        hover.await.unwrap(),
        Some(Ok(language_service_contracts::Hover {
            contents: "fn main".to_owned()
        }))
    );

    // 文件已在服务器上打开：第二次请求不再发送打开通知。
    let host = rig.host.clone();
    let second = tokio::spawn(async move { host.hover(&file, AT).await });
    let asking = end.expect("textDocument/hover").await;
    end.send(&json!({ "jsonrpc": "2.0", "id": asking["id"], "result": null }))
        .await;
    assert_eq!(
        second.await.unwrap(),
        Some(Ok(language_service_contracts::Hover {
            contents: String::new()
        }))
    );
}

#[tokio::test]
async fn concurrent_requests_share_one_launch() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn a() {}\n");

    let first = started(&rig, {
        let host = rig.host.clone();
        let file = file.clone();
        async move { host.hover(&file, AT).await }
    })
    .await;
    // 第一个请求正在启动服务器；此刻再来的请求必须等待，而不是再启动一台。
    let second = tokio::spawn({
        let host = rig.host.clone();
        async move { host.document_symbols(&file).await }
    });
    // 等待者有机会运行到等待处。
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(rig.launches(), 1);

    let (first, mut end) = first;
    // 两个请求共用一次打开：恰好一条打开通知，加上两条请求；顺序取决于
    // 调度。
    let mut methods = Vec::new();
    for _ in 0..3 {
        let message = end.next().await;
        let method = message["method"].as_str().unwrap_or("").to_owned();
        if message.get("id").is_some() {
            let result = if method.ends_with("hover") {
                json!(null)
            } else {
                json!([])
            };
            end.send(&json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }))
                .await;
        }
        methods.push(method);
    }
    assert_eq!(
        methods
            .iter()
            .filter(|method| method.as_str() == "textDocument/didOpen")
            .count(),
        1,
        "{methods:?}"
    );
    assert_eq!(rig.launches(), 1, "the second request reused the server");
    first.await.unwrap();
    second.await.unwrap();
}

#[tokio::test]
async fn a_failing_server_is_retried_until_the_limit_then_waits_for_the_cooldown() {
    let mut limits = Limits::default();
    limits.max_consecutive_failures = 2;
    limits.failure_cooldown = Duration::from_millis(80);
    let rig = Rig::new(&[known("p", "s", "rs")], limits);
    rig.launcher.failing.lock().unwrap().push("p".to_owned());
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn a() {}\n");

    for attempt in 1..=2 {
        let error = failure(rig.host.hover(&file, AT).await);
        assert!(error.contains("was not found"), "{error}");
        assert_eq!(rig.launches(), attempt);
    }
    // 连续失败达到上限：冷却期内不再启动。
    let error = failure(rig.host.hover(&file, AT).await);
    assert_eq!(error, super::EXHAUSTED);
    assert_eq!(rig.launches(), 2);
    assert!(
        rig.statuses
            .statuses
            .lock()
            .unwrap()
            .iter()
            .any(|(_, status, _)| *status == Status::Failed)
    );

    // 冷却结束后重新计数。
    tokio::time::sleep(Duration::from_millis(120)).await;
    let error = failure(rig.host.hover(&file, AT).await);
    assert!(error.contains("was not found"), "{error}");
    assert_eq!(rig.launches(), 3);
}

#[tokio::test]
async fn directories_do_not_share_servers() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    let other = tempfile::tempdir().expect("a temporary directory");
    rig.host.register(&rig.dir).await;
    rig.host.register(other.path()).await;
    let here = rig.write("lib.rs", "fn a() {}\n");
    let there = other.path().join("lib.rs");
    std::fs::write(&there, "fn b() {}\n").expect("the file is written");

    let (here, mut end) = started(&rig, {
        let host = rig.host.clone();
        let file = here.clone();
        async move { host.hover(&file, AT).await }
    })
    .await;
    end.expect("textDocument/didOpen").await;
    let asking = end.expect("textDocument/hover").await;
    end.send(&json!({ "jsonrpc": "2.0", "id": asking["id"], "result": null }))
        .await;
    here.await.unwrap();

    let (there, mut end) = started(&rig, {
        let host = rig.host.clone();
        let file = there.clone();
        async move { host.hover(&file, AT).await }
    })
    .await;
    end.expect("textDocument/didOpen").await;
    let asking = end.expect("textDocument/hover").await;
    end.send(&json!({ "jsonrpc": "2.0", "id": asking["id"], "result": null }))
        .await;
    there.await.unwrap();
    assert_eq!(rig.launches(), 2, "each directory has its own server");

    let statuses = rig.statuses.statuses.lock().unwrap();
    let initialized: Vec<_> = statuses
        .iter()
        .filter(|(_, status, _)| *status == Status::Initialized)
        .map(|(workspace, _, _)| workspace.clone())
        .collect();
    assert_eq!(initialized.len(), 2);
    assert!(initialized.contains(&rig.dir));
    assert!(initialized.contains(&other.path().to_path_buf()));
}

#[tokio::test]
async fn eviction_closes_the_oldest_directory_and_wakes_its_waiters() {
    let mut limits = Limits::default();
    limits.max_directories = 1;
    let rig = Rig::new(&[known("p", "s", "rs")], limits);
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn a() {}\n");
    let hover = tokio::spawn({
        let host = rig.host.clone();
        let file = file.clone();
        async move { host.hover(&file, AT).await }
    });
    // 等到启动器被调用：此刻服务器正在握手，还没有进入目录表。
    tokio::time::timeout(Duration::from_secs(5), async {
        while rig.launches() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the server is launched");

    // 登记新目录会逐出旧目录；旧目录里启动中的服务器还没有进程，但等待者
    // 必须醒来并得到原因。
    let other = tempfile::tempdir().expect("a temporary directory");
    rig.host.register(other.path()).await;
    // 现在完成握手：启动者写回状态时发现目录已被移除。
    let mut end = rig.end();
    end.shake_hands().await;
    let outcome = tokio::time::timeout(Duration::from_secs(2), hover)
        .await
        .expect("the waiter wakes up")
        .unwrap();
    assert_eq!(outcome, Some(Err(super::UNREGISTERED.to_owned())));
}

#[tokio::test]
async fn a_changed_file_is_forwarded_to_the_server_that_opened_it() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn a() {}\n");
    let (hover, mut end) = started(&rig, {
        let host = rig.host.clone();
        let file = file.clone();
        async move { host.hover(&file, AT).await }
    })
    .await;
    end.expect("textDocument/didOpen").await;
    let asking = end.expect("textDocument/hover").await;
    end.send(&json!({ "jsonrpc": "2.0", "id": asking["id"], "result": null }))
        .await;
    hover.await.unwrap();

    std::fs::write(&file, "fn b() {}\n").expect("the file is written");
    rig.host.did_change(&file).await;
    let changed = end.expect("textDocument/didChange").await;
    assert_eq!(
        changed["params"]["contentChanges"][0]["text"],
        "fn b() {}\n"
    );
    end.expect("textDocument/didSave").await;

    // 没有在服务器上打开的文件不会触发同步。
    let other = rig.write("other.rs", "fn c() {}\n");
    rig.host.did_change(&other).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), end.next())
            .await
            .is_err(),
        "an unopened file is not forwarded"
    );
}

/// 引用查询必须声明是否包含声明本身，缺了这个字段服务器会拒绝整个请求。
#[tokio::test]
async fn references_declare_whether_the_declaration_is_included() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn a() {} fn b() { a() }`n");
    let (asking, mut end) = started(&rig, {
        let host = rig.host.clone();
        let file = file.clone();
        async move { host.references(&file, AT).await }
    })
    .await;
    end.expect("textDocument/didOpen").await;
    let request = end.expect("textDocument/references").await;
    assert_eq!(
        request["params"]["context"]["includeDeclaration"],
        json!(true)
    );
    end.send(&json!({ "jsonrpc": "2.0", "id": request["id"], "result": [] }))
        .await;
    assert_eq!(asking.await.unwrap(), Some(Ok(Vec::new())));
}

/// 调用层级的后续请求必须原样带回服务器给出的 range 和 selectionRange。
#[tokio::test]
async fn call_hierarchy_requests_carry_both_ranges_back() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    let file = rig.write("lib.rs", "fn a() {}`n");
    let (asking, mut end) = started(&rig, {
        let host = rig.host.clone();
        let file = file.clone();
        async move { host.call_hierarchy_prepare(&file, AT).await }
    })
    .await;
    end.expect("textDocument/didOpen").await;
    let prepared = end.expect("textDocument/prepareCallHierarchy").await;
    end.send(&json!({
        "jsonrpc": "2.0", "id": prepared["id"],
        "result": [{
            "name": "a", "kind": 12, "uri": prepared["params"]["textDocument"]["uri"],
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 10 } },
            "selectionRange": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 4 } }
        }]
    }))
    .await;
    let items = asking.await.unwrap().expect("a server answered").unwrap();
    assert_eq!(items[0].range, [0, 0, 0, 10]);
    assert_eq!(items[0].selection_range, [0, 3, 0, 4]);
    let host = rig.host.clone();
    let item = items[0].clone();
    let incoming = tokio::spawn(async move { host.incoming_calls(&item).await });
    let request = end.expect("callHierarchy/incomingCalls").await;
    assert_eq!(request["params"]["item"]["range"]["end"]["character"], 10);
    assert_eq!(
        request["params"]["item"]["selectionRange"],
        json!({ "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 4 } })
    );
    end.send(&json!({ "jsonrpc": "2.0", "id": request["id"], "result": [] }))
        .await;
    assert_eq!(incoming.await.unwrap(), Some(Ok(Vec::new())));
}

/// 工作区符号查询不带文件路径：没有运行中的服务器时也要按需启动一台，
/// 而不是报告没有语言服务。
#[tokio::test]
async fn a_workspace_symbol_query_starts_a_server_when_none_is_running() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    assert_eq!(rig.launches(), 0);
    let (asking, mut end) = started(&rig, {
        let host = rig.host.clone();
        let dir = rig.dir.clone();
        async move { host.workspace_symbols(&dir, "target").await }
    })
    .await;
    assert_eq!(rig.launches(), 1, "the query started the server itself");
    let request = end.expect("workspace/symbol").await;
    assert_eq!(request["params"]["query"], "target");
    end.send(&json!({
        "jsonrpc": "2.0", "id": request["id"],
        "result": [{ "name": "target", "kind": 12, "location": { "uri": "file:///a.rs", "range": { "start": { "line": 0, "character": 0 } } } }]
    }))
    .await;
    let symbols = asking.await.unwrap().expect("a server answered").unwrap();
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "target");
}

/// `workspaceSymbol` 不带文件路径，工具在调用前用工作目录本身做连通性检查。
/// 目录没有扩展名，不能按文件的方式查路由，否则工作区查询永远进不到真正的
/// 服务器调用。
#[tokio::test]
async fn a_registered_directory_counts_as_connected_for_workspace_queries() {
    let rig = Rig::new(&[known("p", "s", "rs")], Limits::default());
    rig.host.register(&rig.dir).await;
    // 登记的目录本身没有扩展名。
    assert!(rig.dir.extension().is_none());
    assert!(
        rig.host.is_connected(&rig.dir).await,
        "a registered directory with a routed server must be connected"
    );
    assert!(!rig.host.is_connected(&rig.file("notes.txt")).await);
}
