//! The `update` command in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_update_commands::{
    Factory, UpdateBackend, UpdateCommandGroupPlugin, UpdateHost, UpdateHostPlugin, UpdateLease,
    UpdateOpen, UpdateOutcome, UpdateReport, UpdateRun,
};
use cordis_plugin_sdk::{Context, Runtime};

#[derive(Clone, Default)]
struct FakeBackend {
    calls: Arc<Mutex<Vec<String>>>,
}

impl UpdateBackend for FakeBackend {
    fn run(&self) -> UpdateRun {
        self.calls.lock().unwrap().push("run".into());
        Box::pin(async {
            Ok(UpdateReport {
                current_version: "1.0.0".into(),
                offered_version: Some("1.1.0".into()),
                outcome: UpdateOutcome::Staged,
            })
        })
    }
}

struct FakeHost {
    backend: FakeBackend,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl UpdateHost for FakeHost {
    fn open(&self) -> UpdateOpen {
        let backend: Arc<dyn UpdateBackend> = Arc::new(self.backend.clone());
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(UpdateLease::new(backend, retire)) })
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
        root.plugin(UpdateHostPlugin, host as Arc<dyn UpdateHost>)
            .await
            .unwrap();
    }
    Factory
        .activate(&root, UpdateCommandGroupPlugin, ())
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
async fn sdv_update_group_registers_every_spelling() {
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
    assert!(ids.contains(&"update".to_owned()));
}

#[tokio::test]
async fn sdv_update_runs_the_backend_and_retires_the_mount() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["update"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("Update 1.1.0 staged"));
    assert_eq!(*calls.lock().unwrap(), vec!["run".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_update_accepts_the_flag_aliases() {
    let (_, registry, _, _, _, _) = fixture(&[], false).await;
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    for (alias, id) in [
        (vec!["--update"], "update.flag"),
        (vec!["--upgrade"], "update.upgrade"),
    ] {
        let args: Vec<OsString> = alias.iter().map(OsString::from).collect();
        let intent = InvocationParser::parse(&args, &specs, OutputFormat::Text).unwrap();
        assert_eq!(intent.intent.id, id);
    }
}

#[tokio::test]
async fn sdv_update_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["update"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}
