//! The `models` command in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_model_commands::{
    Factory, ModelBackend, ModelCommandGroupPlugin, ModelHost, ModelHostPlugin, ModelLease, ModelList,
    ModelOpen, ModelProvider,
};
use cordis_plugin_sdk::{Context, Runtime};

#[derive(Clone, Default)]
struct FakeBackend {
    calls: Arc<Mutex<Vec<String>>>,
}

impl ModelBackend for FakeBackend {
    fn list(&self) -> ModelList {
        self.calls.lock().unwrap().push("list".into());
        Box::pin(async {
            Ok(vec![
                ModelProvider {
                    id: "volcano".into(),
                    models: vec!["kimi-k2".into(), "deepseek-v3".into()],
                    default_model: Some("kimi-k2".into()),
                    unavailable_reason: None,
                },
                ModelProvider {
                    id: "community".into(),
                    models: vec![],
                    default_model: None,
                    unavailable_reason: Some("credential_missing".into()),
                },
            ])
        })
    }
}

struct FakeHost {
    backend: FakeBackend,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl ModelHost for FakeHost {
    fn open(&self) -> ModelOpen {
        let backend: Arc<dyn ModelBackend> = Arc::new(self.backend.clone());
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(ModelLease::new(backend, retire)) })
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
            backend: FakeBackend { calls: Arc::clone(&calls) },
            closed: Arc::clone(&closed),
        });
        root.plugin(ModelHostPlugin, host as Arc<dyn ModelHost>)
            .await
            .unwrap();
    }
    Factory
        .activate(&root, ModelCommandGroupPlugin, ())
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
async fn sdv_models_group_registers_the_command() {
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
    assert!(ids.contains(&"models".to_owned()));
}

#[tokio::test]
async fn sdv_models_lists_providers_and_retires_the_mount() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["models"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("volcano  kimi-k2"));
    assert_eq!(*calls.lock().unwrap(), vec!["list".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_models_verbose_prints_the_catalog_as_json() {
    let (_, _, stdout, exit, _, _) = fixture(&["models", "--verbose"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let providers = value["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[0]["id"], "volcano");
    assert_eq!(providers[0]["default_model"], "kimi-k2");
    assert_eq!(providers[1]["unavailable_reason"], "credential_missing");
}

#[tokio::test]
async fn sdv_models_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["models"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}
