//! The plugin commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_plugin_commands::{
    Factory, PackageCheck, PluginCheckBackend, PluginCheckHostPlugin, PluginCheckRun,
    PluginCommandGroupPlugin,
};
use cordis_plugin_sdk::{Context, Runtime};

/// Answers every package with a fixed result and remembers the bytes it received.
#[derive(Clone, Default)]
struct Backend {
    received: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl PluginCheckBackend for Backend {
    fn verify(&self, package: Vec<u8>) -> PluginCheckRun {
        self.received.lock().unwrap().push(package);
        Box::pin(async {
            Ok(PackageCheck {
                plugin_id: "sample.plugin".into(),
                plugin_version: "1.2.3".into(),
                publisher_id: "publisher".into(),
                runtime_kind: "wasm".into(),
                package_sha256: "abc".into(),
            })
        })
    }
}

/// Captures what the orchestrator presents after a command finishes.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Fixture {
    root: Context,
    registry: cordis_plugin_sdk::ServiceRef<CommandRegistry>,
    stdout: Captured,
    exit: tokio::sync::oneshot::Receiver<u8>,
    received: Arc<Mutex<Vec<Vec<u8>>>>,
}

async fn fixture(args: &[OsString], with_backend: bool) -> Fixture {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (exit, requests) = AppExit::channel();
    let (controller, ready) = ReadyController::channel();
    root.plugin(
        CmdlineHostPlugin,
        CmdlineHostConfig::new(args.to_vec(), exit, ready),
    )
    .await
    .unwrap();
    let stdout = Captured::default();
    root.plugin(
        CliPlugin,
        CliConfig::new(Output::new(stdout.clone(), io::sink())),
    )
    .await
    .unwrap();
    let backend = Backend::default();
    if with_backend {
        let shared: Arc<dyn PluginCheckBackend> = Arc::new(backend.clone());
        root.plugin(PluginCheckHostPlugin, shared).await.unwrap();
    }
    Factory
        .activate(&root, PluginCommandGroupPlugin, ())
        .await
        .unwrap();
    controller.commit();
    let registry = root.get::<CommandRegistry>().unwrap();
    Fixture {
        root,
        registry,
        stdout,
        exit: requests,
        received: backend.received.clone(),
    }
}

fn text_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

fn validate(fx: &Fixture, args: &[&str]) -> Result<(), String> {
    let specs = fx.registry.call(|registry, _| registry.list()).unwrap();
    InvocationParser::parse(&text_args(args), &specs, OutputFormat::Text)
        .map(|parsed| parsed.intent)
        .map_err(|error| error.error.to_string())
        .and_then(|intent| {
            fx.registry
                .call(|registry, _| registry.find(&intent.id))
                .unwrap()
                .unwrap()
                .validate(&fx.root, &intent)
                .unwrap()
                .map_err(|error| error.to_string())
        })
}

async fn run(fx: Fixture) -> (u8, String) {
    let code = tokio::time::timeout(std::time::Duration::from_secs(5), fx.exit)
        .await
        .unwrap()
        .unwrap();
    let stdout = fx.stdout.0.lock().unwrap().clone();
    (code, String::from_utf8(stdout).unwrap())
}

#[tokio::test]
async fn sdv_plugin_group_registers_validate_with_the_plugins_spelling() {
    let fx = fixture(&[], false).await;
    let ids = fx
        .registry
        .call(|registry, _| {
            registry
                .list()
                .into_iter()
                .map(|spec| spec.id)
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert!(ids.contains(&"plugin.validate".to_owned()));
    assert!(validate(&fx, &["plugin", "validate", "a.zip"]).is_ok());
    assert!(validate(&fx, &["plugins", "validate", "a.zip"]).is_ok());
}

#[tokio::test]
async fn sdv_plugin_validate_requires_a_package_path() {
    let fx = fixture(&[], false).await;
    for invalid in [
        vec!["plugin", "validate"],
        vec!["plugin", "validate", " "],
        vec!["Plugin", "validate", "a.zip"],
        vec!["validate", "plugin", "a.zip"],
    ] {
        assert!(validate(&fx, &invalid).is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn sdv_plugin_validate_sends_the_package_bytes_to_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("sample.zip");
    std::fs::write(&package, b"not-a-real-package").unwrap();
    let path = package.to_string_lossy().into_owned();
    let fx = fixture(&text_args(&["plugins", "validate", &path]), true).await;
    let received = Arc::clone(&fx.received);
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    assert_eq!(
        stdout,
        "OK  sample.plugin 1.2.3  (wasm, published by publisher)\n"
    );
    assert_eq!(
        *received.lock().unwrap(),
        vec![b"not-a-real-package".to_vec()]
    );
}

#[tokio::test]
async fn sdv_plugin_validate_reports_an_unreadable_package() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.zip");
    let path = path.to_string_lossy().into_owned();
    let fx = fixture(&text_args(&["plugin", "validate", &path]), true).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
}

#[tokio::test]
async fn sdv_plugin_validate_without_the_plugin_manager_fails() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("sample.zip");
    std::fs::write(&package, b"x").unwrap();
    let path = package.to_string_lossy().into_owned();
    let fx = fixture(&text_args(&["plugin", "validate", &path]), false).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
}

#[tokio::test]
async fn sdv_plugin_validate_opens_the_path_exactly_as_given() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join(" leading-space.zip");
    std::fs::write(&package, b"package").unwrap();
    let path = package.to_string_lossy().into_owned();
    let fx = fixture(&text_args(&["plugin", "validate", &path]), true).await;
    let received = Arc::clone(&fx.received);
    let (code, _) = run(fx).await;
    assert_eq!(code, 0);
    assert_eq!(*received.lock().unwrap(), vec![b"package".to_vec()]);
}

#[tokio::test]
async fn sdv_plugin_validate_rejects_an_oversized_package() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("large.zip");
    let file = std::fs::File::create(&package).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(file);
    let path = package.to_string_lossy().into_owned();
    let fx = fixture(&text_args(&["plugin", "validate", &path]), true).await;
    let received = Arc::clone(&fx.received);
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
    assert!(received.lock().unwrap().is_empty());
}

// ---- Plugin management commands ----

use codeagent_plugin_cli_plugin_commands::{
    PluginManagementBackend, PluginManagementHostPlugin, PluginManagementLease,
    PluginManagementOpen,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, EnabledReport, InstallReport,
    InstalledPlugin, MarketplaceSummary, PluginComponents, PluginDetail, PluginError, PluginFuture,
    PluginListFilter, PluginManagementBackend as ManagementBackend, PluginManagementService,
    PluginScope, PluginStatus, RemoveReport, RemoveRequest, SetEnabledRequest,
};

/// A fake plugin management backend that records the calls it receives.
#[derive(Clone, Default)]
struct FakeManagement {
    calls: Arc<Mutex<Vec<String>>>,
}

impl ManagementBackend for FakeManagement {
    fn list<'a>(
        &'a self,
        _directory: Option<&'a std::path::Path>,
        filter: &'a PluginListFilter,
    ) -> PluginFuture<'a, Vec<InstalledPlugin>> {
        self.calls.lock().unwrap().push(format!("list:{filter:?}"));
        Box::pin(async {
            Ok(vec![InstalledPlugin {
                id: "sample@builtin".into(),
                name: "sample".into(),
                marketplace: "builtin".into(),
                version: "1.0.0".into(),
                scope: PluginScope::Managed,
                enabled: true,
                is_builtin: true,
                install_path: std::path::PathBuf::from("/plugins/sample"),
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
        plugin_id: &'a str,
        _scope: Option<PluginScope>,
        _directory: Option<&'a std::path::Path>,
    ) -> PluginFuture<'a, PluginDetail> {
        self.calls.lock().unwrap().push(format!("detail:{plugin_id}"));
        Box::pin(async {
            Ok(PluginDetail {
                installed: InstalledPlugin {
                    id: plugin_id.into(),
                    name: plugin_id.into(),
                    marketplace: "builtin".into(),
                    version: "1.0.0".into(),
                    scope: PluginScope::Managed,
                    enabled: true,
                    is_builtin: true,
                    install_path: std::path::PathBuf::from("/plugins/sample"),
                    installed_at: None,
                    last_updated: None,
                    project_path: None,
                    mcp_servers: Vec::new(),
                    errors: Vec::new(),
                    status: PluginStatus::Enabled,
                },
                description: Some("a sample plugin".into()),
                author: None,
                git_commit_sha: None,
                components: PluginComponents::default(),
            })
        })
    }
    fn install<'a>(&'a self, request: &'a plugin_management_contracts::InstallRequest) -> PluginFuture<'a, InstallReport> {
        self.calls.lock().unwrap().push(format!("install:{}:{:?}", request.plugin_id, request.scope));
        Box::pin(async {
            Ok(InstallReport {
                id: request.plugin_id.clone(),
                version: "2.0.0".into(),
                scope: request.scope,
                install_path: std::path::PathBuf::from("/plugins/sample"),
                previous_version: None,
            })
        })
    }
    fn remove<'a>(&'a self, request: &'a RemoveRequest) -> PluginFuture<'a, RemoveReport> {
        self.calls.lock().unwrap().push(format!("remove:{}", request.plugin_id));
        Box::pin(async {
            Ok(RemoveReport {
                id: request.plugin_id.clone(),
                scope: PluginScope::User,
                removed_path: Some(std::path::PathBuf::from("/plugins/sample")),
                kept_data: request.keep_data,
            })
        })
    }
    fn set_enabled<'a>(&'a self, request: &'a SetEnabledRequest) -> PluginFuture<'a, EnabledReport> {
        self.calls.lock().unwrap().push(format!("set_enabled:{}:{}", request.plugin_id, request.enabled));
        Box::pin(async {
            Ok(EnabledReport {
                id: request.plugin_id.clone(),
                scope: PluginScope::User,
                enabled: request.enabled,
                reverse_dependents: Vec::new(),
            })
        })
    }
    fn marketplaces(&self) -> PluginFuture<'_, Vec<MarketplaceSummary>> {
        self.calls.lock().unwrap().push("marketplaces".into());
        Box::pin(async {
            Ok(vec![MarketplaceSummary {
                name: "sample-market".into(),
                source: serde_json::from_value(serde_json::json!({"source": "directory"})).unwrap(),
                install_location: std::path::PathBuf::from("/market"),
                last_updated: None,
                auto_update: false,
            }])
        })
    }
    fn marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, plugin_management_contracts::MarketplaceDetail> {
        let _ = name;
        Box::pin(async { Err(PluginError::NotFound("unused".into())) })
    }
    fn marketplace_plugin<'a>(
        &'a self,
        _marketplace: &'a str,
        _plugin: &'a str,
    ) -> PluginFuture<'a, plugin_management_contracts::MarketplacePlugin> {
        Box::pin(async { Err(PluginError::NotFound("unused".into())) })
    }
    fn add_marketplace<'a>(&'a self, request: &'a AddMarketplaceRequest) -> PluginFuture<'a, plugin_management_contracts::AddedMarketplace> {
        self.calls.lock().unwrap().push(format!("add_marketplace:{}", request.source));
        Box::pin(async {
            Ok(plugin_management_contracts::AddedMarketplace {
                name: "sample-market".into(),
                already_materialized: false,
            })
        })
    }
    fn remove_marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, plugin_management_contracts::RemovedMarketplace> {
        self.calls.lock().unwrap().push(format!("remove_marketplace:{name}"));
        Box::pin(async {
            Ok(plugin_management_contracts::RemovedMarketplace {
                name: name.into(),
                removed_plugins: Vec::new(),
            })
        })
    }
    fn refresh_marketplace<'a>(&'a self, name: &'a str) -> PluginFuture<'a, MarketplaceSummary> {
        self.calls.lock().unwrap().push(format!("refresh_marketplace:{name}"));
        Box::pin(async {
            Ok(MarketplaceSummary {
                name: name.into(),
                source: serde_json::from_value(serde_json::json!({"source": "directory"})).unwrap(),
                install_location: std::path::PathBuf::from("/market"),
                last_updated: None,
                auto_update: false,
            })
        })
    }
    fn set_marketplace_auto_update<'a>(&'a self, _name: &'a str, _auto_update: bool) -> PluginFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct FakeHost {
    management: FakeManagement,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl PluginManagementBackend for FakeHost {
    fn open(&self) -> PluginManagementOpen {
        let service = Arc::new(PluginManagementService::new(self.management.clone()));
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(PluginManagementLease::new(service, retire)) })
    }
}

async fn management_fixture(args: &[&str]) -> (Fixture, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<bool>>>) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (exit, requests) = AppExit::channel();
    let (controller, ready) = ReadyController::channel();
    root.plugin(
        CmdlineHostPlugin,
        CmdlineHostConfig::new(text_args(args), exit, ready),
    )
    .await
    .unwrap();
    let stdout = Captured::default();
    root.plugin(
        CliPlugin,
        CliConfig::new(Output::new(stdout.clone(), io::sink())),
    )
    .await
    .unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(Mutex::new(Vec::new()));
    let host = Arc::new(FakeHost {
        management: FakeManagement { calls: Arc::clone(&calls) },
        closed: Arc::clone(&closed),
    });
    root.plugin(PluginManagementHostPlugin, host as Arc<dyn PluginManagementBackend>)
        .await
        .unwrap();
    Factory
        .activate(&root, PluginCommandGroupPlugin, ())
        .await
        .unwrap();
    controller.commit();
    let registry = root.get::<CommandRegistry>().unwrap();
    (
        Fixture {
            root,
            registry,
            stdout,
            exit: requests,
            received: Default::default(),
        },
        calls,
        closed,
    )
}

#[tokio::test]
async fn sdv_plugin_group_registers_every_management_command() {
    let fx = fixture(&[], false).await;
    let ids = fx
        .registry
        .call(|registry, _| {
            registry
                .list()
                .into_iter()
                .map(|spec| spec.id)
                .collect::<Vec<_>>()
        })
        .unwrap();
    for id in [
        "plugin.validate",
        "plugin.list",
        "plugin.detail",
        "plugin.install",
        "plugin.uninstall",
        "plugin.enable",
        "plugin.disable",
        "plugin.marketplace",
    ] {
        assert!(ids.contains(&id.to_owned()), "{id}");
    }
    assert!(!ids.iter().any(|id| id == "plugin.update" || id == "plugin.add"));
}

#[tokio::test]
async fn sdv_plugin_list_calls_the_management_service_and_retires_the_mount() {
    let (fx, calls, closed) = management_fixture(&["plugin", "list"]).await;
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    assert!(stdout.contains("sample@builtin"));
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(calls.lock().unwrap()[0].starts_with("list:"));
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_plugin_list_json_prints_the_data_document() {
    let (fx, _, _) = management_fixture(&["plugin", "list", "--json"]).await;
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["plugins"][0]["id"], "sample@builtin");
}

#[tokio::test]
async fn sdv_plugin_marketplace_list_json_prints_the_data_document() {
    let (fx, _, _) = management_fixture(&["plugin", "marketplace", "list", "--json"]).await;
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["marketplaces"][0]["name"], "sample-market");
}

#[tokio::test]
async fn sdv_plugin_install_passes_the_scope_and_reports_the_version() {
    let (fx, calls, _) = management_fixture(&["plugin", "install", "sample@market", "--scope", "project"]).await;
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    assert!(stdout.contains("Installed sample 2.0.0 (project)"));
    assert_eq!(*calls.lock().unwrap(), vec!["install:sample:Project".to_owned()]);
}

#[tokio::test]
async fn sdv_plugin_disable_reports_the_new_state() {
    let (fx, calls, _) = management_fixture(&["plugin", "disable", "sample@market"]).await;
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    assert!(stdout.contains("Disabled sample@market"));
    assert_eq!(*calls.lock().unwrap(), vec!["set_enabled:sample@market:false".to_owned()]);
}

#[tokio::test]
async fn sdv_plugin_marketplace_add_reports_the_marketplace_name() {
    let (fx, calls, _) = management_fixture(&["plugin", "marketplace", "add", "./market"]).await;
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    assert!(stdout.contains("Added marketplace sample-market"));
    assert_eq!(*calls.lock().unwrap(), vec!["add_marketplace:./market".to_owned()]);
}

#[tokio::test]
async fn sdv_plugin_management_rejects_an_unknown_scope() {
    let fx = fixture(&[], false).await;
    assert!(validate(&fx, &["plugin", "install", "sample", "--scope", "managed"]).is_err());
    assert!(validate(&fx, &["plugin", "install", "sample", "--scope", "bogus"]).is_err());
}

#[tokio::test]
async fn sdv_plugin_management_requires_a_plugin_identifier() {
    let fx = fixture(&[], false).await;
    for invalid in [
        vec!["plugin", "detail"],
        vec!["plugin", "install"],
        vec!["plugin", "uninstall"],
        vec!["plugin", "enable"],
        vec!["plugin", "disable"],
        vec!["plugin", "marketplace", "add"],
        vec!["plugin", "marketplace", "remove"],
    ] {
        assert!(validate(&fx, &invalid).is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn sdv_plugin_management_without_the_host_fails() {
    let fx = fixture(&text_args(&["plugin", "list"]), false).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
}
