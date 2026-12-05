//! The `serve` command dispatched by the real CLI orchestrator.
use std::{
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_serve_commands::{
    COMMAND_ID, Factory, ServeCommandGroupPlugin, ServerLaunch, ServerLaunchBackend,
    ServerLaunchPlugin, ServerRun,
};
use cordis_plugin_sdk::{Context, Runtime};
use tokio::sync::Notify;

/// Records the launch the command requests and finishes when the test stops it.
#[derive(Clone, Default)]
struct Launcher {
    requests: Arc<Mutex<Vec<ServerLaunch>>>,
    running: Arc<AtomicUsize>,
    stop: Arc<Notify>,
}

impl ServerLaunchBackend for Launcher {
    fn launch(&self, request: ServerLaunch) -> ServerRun {
        self.requests.lock().unwrap().push(request);
        self.running.fetch_add(1, Ordering::SeqCst);
        let stop = self.stop.clone();
        Box::pin(async move {
            stop.notified().await;
            Ok(())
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
}

/// Mounts the product's CLI plugins, optionally with a host launcher.
async fn fixture(args: &[&str], launcher: Option<Launcher>) -> Fixture {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let args = args.iter().map(OsString::from).collect();
    let (exit, requests) = AppExit::channel();
    let (controller, ready) = ReadyController::channel();
    root.plugin(CmdlineHostPlugin, CmdlineHostConfig::new(args, exit, ready))
        .await
        .unwrap();
    let stdout = Captured::default();
    root.plugin(
        CliPlugin,
        CliConfig::new(Output::new(stdout.clone(), io::sink())),
    )
    .await
    .unwrap();
    if let Some(launcher) = launcher {
        let backend: Arc<dyn ServerLaunchBackend> = Arc::new(launcher);
        root.plugin(ServerLaunchPlugin, backend).await.unwrap();
    }
    Factory
        .activate(&root, ServeCommandGroupPlugin, ())
        .await
        .unwrap();
    // The product host commits readiness once its command groups are active.
    controller.commit();
    let registry = root.get::<CommandRegistry>().unwrap();
    Fixture {
        root,
        registry,
        stdout,
        exit: requests,
    }
}

fn command_ids(registry: &cordis_plugin_sdk::ServiceRef<CommandRegistry>) -> Vec<String> {
    registry
        .call(|registry, _| {
            registry
                .list()
                .into_iter()
                .map(|spec| spec.id)
                .collect::<Vec<_>>()
        })
        .unwrap()
}

fn intent(
    fx: &Fixture,
    args: &[&str],
) -> Result<cmdline_contracts::CommandIntent, cmdline_contracts::ArgumentError> {
    let specs = fx.registry.call(|registry, _| registry.list()).unwrap();
    let args = args.iter().map(OsString::from).collect::<Vec<_>>();
    InvocationParser::parse(&args, &specs, OutputFormat::Text)
        .map(|parsed| parsed.intent)
        .map_err(|error| error.error)
}

fn validate(fx: &Fixture, args: &[&str]) -> Result<(), cmdline_contracts::ArgumentError> {
    intent(fx, args).and_then(|intent| {
        fx.registry
            .call(|registry, _| registry.find(&intent.id))
            .unwrap()
            .unwrap()
            .validate(&fx.root, &intent)
            .unwrap()
    })
}

#[tokio::test]
async fn sdv_serve_group_injection() {
    let fx = fixture(&[], None).await;
    assert_eq!(command_ids(&fx.registry), [COMMAND_ID]);
}

#[tokio::test]
async fn sdv_serve_validates_launcher_arguments() {
    let fx = fixture(&[], None).await;
    for valid in [
        vec!["serve"],
        vec!["serve", "--config-dir", "data"],
        vec![
            "serve",
            "--config-dir",
            "data",
            "--host",
            "localhost",
            "--port",
            "7000",
            "--settings",
            "profile.yaml",
            "--skip-safe-check",
        ],
        vec!["serve", "--config-dir", "data", "--host", "[::1]"],
        vec!["serve", "--config-dir", "data", "--token", "caller-token"],
    ] {
        assert!(validate(&fx, &valid).is_ok(), "{valid:?}");
    }
    for invalid in [
        vec!["serve", "--config-dir", "data", "--host", "192.0.2.1"],
        vec!["serve", "--config-dir", "data", "--port", "70000"],
        vec!["serve", "--config-dir", "data", "--host"],
        vec!["serve", "--config-dir", "data", "--token", " "],
    ] {
        assert!(validate(&fx, &invalid).is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn sdv_serve_runs_the_host_launcher_until_it_stops() {
    let launcher = Launcher::default();
    let fx = fixture(
        &[
            "serve",
            "--config-dir",
            "data",
            "--host",
            "localhost",
            "--port",
            "7000",
            "--settings",
            "profile.yaml",
            "--token",
            "caller-token",
        ],
        Some(launcher.clone()),
    )
    .await;
    let finished = tokio::spawn(fx.exit);
    tokio::task::yield_now().await;
    assert_eq!(launcher.running.load(Ordering::SeqCst), 1);
    assert!(!finished.is_finished());
    {
        let requests = launcher.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].data_dir, Some(PathBuf::from("data")));
        assert_eq!(requests[0].bind, "127.0.0.1:7000".parse().unwrap());
        assert_eq!(requests[0].settings, Some(PathBuf::from("profile.yaml")));
        assert_eq!(requests[0].token.as_deref(), Some("caller-token"));
    }
    launcher.stop.notify_one();
    let code = tokio::time::timeout(std::time::Duration::from_secs(5), finished)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(code, 0);
    let stdout = fx.stdout.0.lock().unwrap().clone();
    // The ready line is written by the server itself; text mode presents an empty result.
    assert_eq!(stdout, b"\n");
}

#[tokio::test]
async fn sdv_serve_without_a_host_launcher_fails_to_start() {
    let fx = fixture(&["serve", "--config-dir", "data"], None).await;
    let code = tokio::time::timeout(std::time::Duration::from_secs(5), fx.exit)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code, 2);
}

#[tokio::test]
async fn sdv_serve_keeps_the_token_out_of_debug_output() {
    let launch = ServerLaunch::new(
        Some(PathBuf::from("data")),
        None,
        None,
        None,
        Some("caller-token"),
    )
    .unwrap();
    assert_eq!(launch.token.as_deref(), Some("caller-token"));
    assert!(!format!("{launch:?}").contains("caller-token"));
}
