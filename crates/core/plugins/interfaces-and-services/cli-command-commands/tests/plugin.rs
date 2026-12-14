//! The `command` commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_command_commands::{
    CommandBackend, CommandCommandGroupPlugin, CommandHostPlugin, CommandLease, CommandOpen,
    CommandService, Factory,
};
use cordis_plugin_sdk::{Context, Runtime};
use skill_command_contracts::{
    CommandCatalogBackend, CommandCatalogService as CatalogService, CommandDefinition,
    CommandProvider, CommandSummary, ExtensionError, ExtensionProviderId, ExtensionScope,
};

#[derive(Clone, Default)]
struct FakeCatalog {
    calls: Arc<Mutex<Vec<String>>>,
}

fn summary(name: &str) -> CommandSummary {
    CommandSummary {
        name: name.into(),
        description: "a sample command".into(),
        scope: ExtensionScope::User,
        path: format!("/commands/{name}/cmd.md"),
        fields: Default::default(),
    }
}

impl CommandCatalogBackend for FakeCatalog {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.calls.lock().unwrap().push("list".into());
        Ok(vec![summary("release")])
    }
    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.calls.lock().unwrap().push(format!("get:{name}"));
        Ok(CommandDefinition {
            summary: summary(name),
            content: "Run the release steps.".into(),
            directory: std::path::PathBuf::from("/commands/release"),
        })
    }
    fn load(&self, _name: &str) -> Result<String, ExtensionError> {
        Ok("Run the release steps.".into())
    }
    fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove:{name}"));
        Ok(true)
    }
    fn register_provider(&self, _provider: Arc<dyn CommandProvider>) -> ExtensionProviderId {
        0
    }
    fn unregister_provider(&self, _id: ExtensionProviderId) {}
    fn retire(&self) {}
}

struct FakeHost {
    catalog: FakeCatalog,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl CommandBackend for FakeHost {
    fn open(&self) -> CommandOpen {
        let service = Arc::new(CatalogService::new(self.catalog.clone()));
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(CommandLease::new(service, retire)) })
    }
}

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

async fn fixture(
    args: &[&str],
    with_host: bool,
) -> (
    Context,
    cordis_plugin_sdk::ServiceRef<CommandRegistry>,
    Captured,
    tokio::sync::oneshot::Receiver<u8>,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<bool>>>,
) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (exit, requests) = AppExit::channel();
    let (controller, ready) = ReadyController::channel();
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    root.plugin(
        CmdlineHostPlugin,
        CmdlineHostConfig::new(args, exit, ready),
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
    if with_host {
        let host = Arc::new(FakeHost {
            catalog: FakeCatalog {
                calls: Arc::clone(&calls),
            },
            closed: Arc::clone(&closed),
        });
        root.plugin(CommandHostPlugin, host as Arc<dyn CommandBackend>)
            .await
            .unwrap();
    }
    Factory
        .activate(&root, CommandCommandGroupPlugin, ())
        .await
        .unwrap();
    controller.commit();
    let registry = root.get::<CommandRegistry>().unwrap();
    (root, registry, stdout, requests, calls, closed)
}

async fn run(stdout: Captured, exit: tokio::sync::oneshot::Receiver<u8>) -> (u8, String) {
    let code = tokio::time::timeout(std::time::Duration::from_secs(5), exit)
        .await
        .unwrap()
        .unwrap();
    let stdout = stdout.0.lock().unwrap().clone();
    (code, String::from_utf8(stdout).unwrap())
}

#[tokio::test]
async fn sdv_commands_group_registers_every_command() {
    let (_, registry, _, _, _, _) = fixture(&[], false).await;
    let ids = registry
        .call(|registry, _| {
            registry
                .list()
                .into_iter()
                .map(|spec| spec.id)
                .collect::<Vec<_>>()
        })
        .unwrap();
    for id in ["command.list", "command.show", "command.delete"] {
        assert!(ids.contains(&id.to_owned()), "{id}");
    }
    assert!(!ids.iter().any(|id| id == "command.add"));
}

#[tokio::test]
async fn sdv_commands_list_calls_the_catalog_and_retires_the_mount() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["command", "list"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("release"));
    assert_eq!(*calls.lock().unwrap(), vec!["list".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_commands_json_prints_the_data_document() {
    let (_, _, stdout, exit, _, _) = fixture(&["command", "list", "--json"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(value["commands"][0]["name"], "release");
}

#[tokio::test]
async fn sdv_commands_show_prints_the_content() {
    let (_, _, stdout, exit, calls, _) = fixture(&["cmd", "show", "release"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("Run the release steps."));
    assert_eq!(*calls.lock().unwrap(), vec!["get:release".to_owned()]);
}

#[tokio::test]
async fn sdv_commands_rejects_a_missing_name() {
    let (root, registry, _, _, _, _) = fixture(&[], false).await;
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    for invalid in [vec!["command", "show"], vec!["command", "delete"]] {
        let args: Vec<OsString> = invalid.iter().map(OsString::from).collect();
        assert!(
            InvocationParser::parse(&args, &specs, OutputFormat::Text).is_err(),
            "{invalid:?}"
        );
    }
    let _ = root;
}

#[tokio::test]
async fn sdv_commands_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["command", "list"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}

#[tokio::test]
async fn sdv_commands_delete_reports_the_outcome() {
    let (_, _, stdout, exit, calls, _) = fixture(&["commands", "delete", "release"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("Deleted release"));
    assert_eq!(*calls.lock().unwrap(), vec!["remove:release".to_owned()]);
}
