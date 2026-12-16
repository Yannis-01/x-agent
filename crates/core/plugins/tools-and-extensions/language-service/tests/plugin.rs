//! 生命周期：插件挂载后发布语言服务，退役后撤回并关闭服务器。

use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    Plugin, PluginRunContext, PreparedPlugin, Runtime, Service, ServiceVisibility,
};
use language_service_contracts::{
    LanguageServiceSlot, LspPosition, ServerLaunchError, ServerLaunchFuture, ServerLauncher,
    ServerProcess, ServerRequest, ServerStdioPipes,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, AddedMarketplace, EnabledReport, InstallReport, InstallRequest,
    InstalledPlugin, MarketplaceDetail, MarketplacePlugin, MarketplaceSummary, PluginDetail,
    PluginError, PluginFuture, PluginListFilter, PluginManagementBackend, PluginManagementService,
    PluginScope, PluginStatus, RemoveReport, RemoveRequest, RemovedMarketplace, SetEnabledRequest,
};
use serde_json::Value;
use std::convert::Infallible;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// 测试持有的服务器端。
struct ServerEnd {
    reads: BufReader<DuplexStream>,
    writes: DuplexStream,
}

impl ServerEnd {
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
}

/// 启动即失败的启动器：这里只需要确认服务已发布、请求能走到启动器。
struct FailingLauncher {
    launches: AtomicUsize,
}

impl ServerLauncher for FailingLauncher {
    fn launch(&self, _request: &ServerRequest) -> ServerLaunchFuture<'_> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Err(ServerLaunchError {
                message: "no language server is installed for the test".to_owned(),
            })
        })
    }
}

/// 记录关闭次数的进程句柄，配合能完成握手的启动器使用。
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

/// 能完成握手的启动器。
struct HandshakingLauncher {
    ends: Mutex<Vec<ServerEnd>>,
    shutdowns: Arc<AtomicUsize>,
}

impl ServerLauncher for HandshakingLauncher {
    fn launch(&self, _request: &ServerRequest) -> ServerLaunchFuture<'_> {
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

fn config(
    directory: &Path,
    launcher: Arc<dyn ServerLauncher>,
) -> codeagent_plugin_language_service::LanguageServiceConfig {
    codeagent_plugin_language_service::LanguageServiceConfig {
        directory: Arc::from(directory),
        launcher,
    }
}

/// 报告 `rust-analyzer-lsp` 已启用的最小插件管理后端。
struct RustAnalyzerEnabled;

impl PluginManagementBackend for RustAnalyzerEnabled {
    fn list<'a>(
        &'a self,
        _directory: Option<&'a Path>,
        _filter: &'a PluginListFilter,
    ) -> PluginFuture<'a, Vec<InstalledPlugin>> {
        Box::pin(async move {
            Ok(vec![InstalledPlugin {
                id: "rust-analyzer-lsp@builtin".to_owned(),
                name: "rust-analyzer-lsp".to_owned(),
                marketplace: "builtin".to_owned(),
                version: "0.0.0".to_owned(),
                scope: PluginScope::Managed,
                enabled: true,
                is_builtin: true,
                install_path: PathBuf::new(),
                installed_at: None,
                last_updated: None,
                project_path: None,
                mcp_servers: Vec::new(),
                errors: Vec::new(),
                status: PluginStatus::Enabled,
            }])
        })
    }

    fn detail<'a>(
        &'a self,
        _plugin_id: &'a str,
        _scope: Option<PluginScope>,
        _directory: Option<&'a Path>,
    ) -> PluginFuture<'a, PluginDetail> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn install<'a>(&'a self, _request: &'a InstallRequest) -> PluginFuture<'a, InstallReport> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn remove<'a>(&'a self, _request: &'a RemoveRequest) -> PluginFuture<'a, RemoveReport> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn set_enabled<'a>(
        &'a self,
        _request: &'a SetEnabledRequest,
    ) -> PluginFuture<'a, EnabledReport> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn marketplaces(&self) -> PluginFuture<'_, Vec<MarketplaceSummary>> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn marketplace<'a>(&'a self, _name: &'a str) -> PluginFuture<'a, MarketplaceDetail> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn marketplace_plugin<'a>(
        &'a self,
        _marketplace: &'a str,
        _plugin: &'a str,
    ) -> PluginFuture<'a, MarketplacePlugin> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn add_marketplace<'a>(
        &'a self,
        _request: &'a AddMarketplaceRequest,
    ) -> PluginFuture<'a, AddedMarketplace> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn remove_marketplace<'a>(&'a self, _name: &'a str) -> PluginFuture<'a, RemovedMarketplace> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn refresh_marketplace<'a>(&'a self, _name: &'a str) -> PluginFuture<'a, MarketplaceSummary> {
        Box::pin(async move { Err(unsupported()) })
    }

    fn set_marketplace_auto_update<'a>(
        &'a self,
        _name: &'a str,
        _auto_update: bool,
    ) -> PluginFuture<'a, ()> {
        Box::pin(async move { Err(unsupported()) })
    }
}

fn unsupported() -> PluginError {
    PluginError::Unsupported("this operation is not part of the test".to_owned())
}

#[tokio::test]
async fn the_service_is_published_while_mounted_and_withdrawn_on_dispose() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let published = || {
        context
            .reflect()
            .get::<LanguageServiceSlot>(ServiceVisibility::Published)
            .unwrap()
    };
    assert!(published().is_none());

    let launcher = Arc::new(FailingLauncher {
        launches: AtomicUsize::new(0),
    });
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                codeagent_plugin_language_service::LanguageServicePlugin,
                config(
                    directory.path(),
                    Arc::clone(&launcher) as Arc<dyn ServerLauncher>,
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let slot = published().expect("the language service is published");
    // 没有启用的内置语言服务器：没有路由，任何文件都算未连接。
    assert!(!slot.0.is_connected(&directory.path().join("lib.rs")).await);
    assert_eq!(launcher.launches.load(Ordering::SeqCst), 0);

    fiber.dispose().await.unwrap();
    assert!(published().is_none());
}

#[tokio::test]
async fn the_factory_reports_its_logical_plugin_identity() {
    let factory = codeagent_plugin_language_service::Factory;
    assert_eq!(factory.descriptor().plugin_id, "language_service");
    assert_eq!(
        codeagent_plugin_language_service::PLUGIN_ID,
        "language_service"
    );
}

#[tokio::test]
async fn disposing_the_plugin_closes_the_servers_it_started() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let management = context
        .spawn(
            PreparedPlugin::prepare(
                ServiceHost {
                    service: Arc::new(PluginManagementService::new(RustAnalyzerEnabled)),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    management.ready().await.expect("the service host is ready");
    let shutdowns = Arc::new(AtomicUsize::new(0));
    let launcher = Arc::new(HandshakingLauncher {
        ends: Mutex::new(Vec::new()),
        shutdowns: Arc::clone(&shutdowns),
    });
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                codeagent_plugin_language_service::LanguageServicePlugin,
                config(
                    directory.path(),
                    Arc::clone(&launcher) as Arc<dyn ServerLauncher>,
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let slot = context
        .reflect()
        .get::<LanguageServiceSlot>(ServiceVisibility::Published)
        .unwrap()
        .expect("the language service is published");
    let file = directory.path().join("lib.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    assert!(
        slot.0.is_connected(&file).await,
        "rust-analyzer-lsp is enabled"
    );

    let asking = {
        let service = Arc::clone(&slot.0);
        let file = file.clone();
        tokio::spawn(async move { service.hover(&file, LspPosition::default()).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while launcher.ends.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the server is launched");
    let mut end = launcher.ends.lock().unwrap().remove(0);
    let initialize = end.next().await;
    assert_eq!(initialize["method"], "initialize");
    assert_eq!(
        initialize["params"]["rootUri"],
        url::Url::from_file_path(directory.path()).unwrap().as_str()
    );
    end.send(&serde_json::json!({
        "jsonrpc": "2.0", "id": initialize["id"],
        "result": { "capabilities": {} }
    }))
    .await;
    assert_eq!(end.next().await["method"], "initialized");
    assert_eq!(end.next().await["method"], "textDocument/didOpen");
    let hover = end.next().await;
    assert_eq!(hover["method"], "textDocument/hover");
    end.send(&serde_json::json!({
        "jsonrpc": "2.0", "id": hover["id"],
        "result": { "contents": "fn main" }
    }))
    .await;
    assert_eq!(
        asking.await.unwrap(),
        Some(Ok(language_service_contracts::Hover {
            contents: "fn main".to_owned()
        }))
    );

    fiber.dispose().await.unwrap();
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    management.dispose().await.unwrap();
}

/// 测试用插件：挂载后发布一个现成的服务。
struct ServiceHost<S: Service> {
    service: Arc<S>,
}

impl<S: Service + 'static> Plugin for ServiceHost<S> {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.language-service.service-host"
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, (): &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::clone(&self.service))
            .map(|_| ())
            .map_err(|error| std::io::Error::other(error.to_string()))
    }
}
