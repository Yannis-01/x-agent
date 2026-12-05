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
    assert_eq!(ids, ["plugin.validate"]);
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
