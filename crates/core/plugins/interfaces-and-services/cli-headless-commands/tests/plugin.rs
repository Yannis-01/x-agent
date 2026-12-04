//! The -p/--print command in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_headless_commands::{
    Factory, HeadlessBackend, HeadlessCommandGroupPlugin, HeadlessHostPlugin, HeadlessOutcome,
    HeadlessRun,
};
use cordis_plugin_sdk::{Context, Runtime};

/// Answers every prompt with a fixed reply and remembers what it was asked.
#[derive(Clone, Default)]
struct Backend {
    asked: Arc<Mutex<Vec<String>>>,
}

impl HeadlessBackend for Backend {
    fn run(&self, prompt: String) -> HeadlessRun {
        self.asked.lock().unwrap().push(prompt.clone());
        Box::pin(async move {
            Ok(HeadlessOutcome {
                reply: Some(format!("echo: {prompt}")),
                failure: None,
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
    asked: Arc<Mutex<Vec<String>>>,
}

async fn fixture(args: &[&str], with_backend: bool) -> Fixture {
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
    let backend = Backend::default();
    if with_backend {
        let shared: Arc<dyn HeadlessBackend> = Arc::new(backend.clone());
        root.plugin(HeadlessHostPlugin, shared).await.unwrap();
    }
    Factory
        .activate(&root, HeadlessCommandGroupPlugin, ())
        .await
        .unwrap();
    controller.commit();
    let registry = root.get::<CommandRegistry>().unwrap();
    Fixture {
        root,
        registry,
        stdout,
        exit: requests,
        asked: backend.asked.clone(),
    }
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
async fn sdv_print_accepts_both_spellings_and_prints_the_reply() {
    for spelling in ["-p", "--print"] {
        let fx = fixture(&[spelling, "hello there"], true).await;
        let asked = Arc::clone(&fx.asked);
        let (code, stdout) = run(fx).await;
        assert_eq!(code, 0, "{spelling}");
        assert_eq!(stdout, "echo: hello there\n", "{spelling}");
        assert_eq!(*asked.lock().unwrap(), vec!["hello there".to_owned()]);
    }
}

#[tokio::test]
async fn sdv_print_requires_a_prompt() {
    let fx = fixture(&["-p"], true).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 1);

    let fx = fixture(&["-p", "   "], true).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 1);
}

#[tokio::test]
async fn sdv_print_reports_a_failed_run() {
    struct Failing;
    impl HeadlessBackend for Failing {
        fn run(&self, _: String) -> HeadlessRun {
            Box::pin(async {
                Ok(HeadlessOutcome {
                    reply: None,
                    failure: Some("no model answered".into()),
                })
            })
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (exit, requests) = AppExit::channel();
    let (controller, ready) = ReadyController::channel();
    root.plugin(
        CmdlineHostPlugin,
        CmdlineHostConfig::new(
            vec![OsString::from("-p"), OsString::from("hi")],
            exit,
            ready,
        ),
    )
    .await
    .unwrap();
    root.plugin(
        CliPlugin,
        CliConfig::new(Output::new(io::sink(), io::sink())),
    )
    .await
    .unwrap();
    let shared: Arc<dyn HeadlessBackend> = Arc::new(Failing);
    root.plugin(HeadlessHostPlugin, shared).await.unwrap();
    Factory
        .activate(&root, HeadlessCommandGroupPlugin, ())
        .await
        .unwrap();
    controller.commit();
    let code = tokio::time::timeout(std::time::Duration::from_secs(5), requests)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code, 2);
}

#[tokio::test]
async fn sdv_print_without_the_agent_runtime_fails() {
    let fx = fixture(&["-p", "hi"], false).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
}
