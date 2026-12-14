//! The `sessions` and `log` commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_session_commands::{
    Factory, SessionBackend, SessionCommandGroupPlugin, SessionDelete, SessionEntry, SessionHost,
    SessionHostPlugin, SessionLease, SessionList, SessionLog, SessionOpen,
};
use cordis_plugin_sdk::{Context, Runtime};

#[derive(Clone, Default)]
struct FakeBackend {
    calls: Arc<Mutex<Vec<String>>>,
}

impl SessionBackend for FakeBackend {
    fn list(&self, all: bool, directory: Option<&Path>) -> SessionList {
        self.calls.lock().unwrap().push(format!(
            "list:{all}:{}",
            directory.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
        ));
        Box::pin(async {
            Ok(vec![SessionEntry {
                id: "session-1".into(),
                title: Some("a sample session".into()),
                directory: Some("D:\\work".into()),
                updated_at: Some(1_700_000_000),
                message_count: Some(4),
                file_size: Some(2048),
            }])
        })
    }
    fn delete(&self, id: &str) -> SessionDelete {
        self.calls.lock().unwrap().push(format!("delete:{id}"));
        let known = id == "session-1";
        Box::pin(async move { Ok(known) })
    }
    fn read_log(&self, id: &str) -> SessionLog {
        self.calls.lock().unwrap().push(format!("log:{id}"));
        Box::pin(async { Ok(vec!["{\"type\":\"init\"}".into()]) })
    }
}

struct FakeHost {
    backend: FakeBackend,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl SessionHost for FakeHost {
    fn open(&self) -> SessionOpen {
        let backend: Arc<dyn SessionBackend> = Arc::new(self.backend.clone());
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(SessionLease::new(backend, retire)) })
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
        root.plugin(SessionHostPlugin, host as Arc<dyn SessionHost>)
            .await
            .unwrap();
    }
    Factory
        .activate(&root, SessionCommandGroupPlugin, ())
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
async fn sdv_sessions_group_registers_every_command() {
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
    for id in ["sessions.list", "sessions.delete", "log"] {
        assert!(ids.contains(&id.to_owned()), "{id}");
    }
}

#[tokio::test]
async fn sdv_sessions_list_passes_the_project_filter() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["sessions", "list"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("session-1"));
    assert_eq!(*calls.lock().unwrap(), vec!["list:false:.".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_sessions_list_all_drops_the_directory() {
    let (_, _, _, exit, calls, _) = fixture(&["sessions", "list", "--all"], true).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 0);
    assert_eq!(*calls.lock().unwrap(), vec!["list:true:".to_owned()]);
}

#[tokio::test]
async fn sdv_sessions_delete_and_log_call_the_backend() {
    let (_, _, stdout, exit, calls, _) = fixture(&["sessions", "delete", "session-1"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("Deleted session-1"));
    assert_eq!(*calls.lock().unwrap(), vec!["delete:session-1".to_owned()]);
}

#[tokio::test]
async fn sdv_log_prints_the_transcript() {
    let (_, _, stdout, exit, calls, _) = fixture(&["log", "session-1"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("\"type\":\"init\""));
    assert_eq!(*calls.lock().unwrap(), vec!["log:session-1".to_owned()]);
}

#[tokio::test]
async fn sdv_sessions_rejects_a_missing_id() {
    let (root, registry, _, _, _, _) = fixture(&[], false).await;
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    for invalid in [vec!["sessions", "delete"], vec!["log"]] {
        let args: Vec<OsString> = invalid.iter().map(OsString::from).collect();
        assert!(
            InvocationParser::parse(&args, &specs, OutputFormat::Text).is_err(),
            "{invalid:?}"
        );
    }
    let _ = root;
}

#[tokio::test]
async fn sdv_sessions_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["sessions", "list"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}
