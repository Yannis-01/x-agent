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
    HeadlessRequest, HeadlessRun, PermissionMode,
};
use cordis_plugin_sdk::{Context, Runtime};

/// Answers every request with a fixed reply and remembers what it was asked.
#[derive(Clone, Default)]
struct Backend {
    asked: Arc<Mutex<Vec<HeadlessRequest>>>,
}

impl HeadlessBackend for Backend {
    fn run(&self, request: HeadlessRequest) -> HeadlessRun {
        self.asked.lock().unwrap().push(request);
        Box::pin(async {
            Ok(HeadlessOutcome {
                reply: Some("pong".into()),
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
    asked: Arc<Mutex<Vec<HeadlessRequest>>>,
}

fn text_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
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

fn validate(fx: &Fixture, args: &[&str]) -> Result<(), String> {
    let specs = fx.registry.call(|registry, _| registry.list()).unwrap();
    let parsed =
        cli_framework::InvocationParser::parse(&text_args(args), &specs, Default::default())
            .map_err(|error| error.error.to_string())?;
    fx.registry
        .call(|registry, _| registry.find(&parsed.intent.id))
        .unwrap()
        .unwrap()
        .validate(&fx.root, &parsed.intent)
        .unwrap()
        .map_err(|error| error.to_string())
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
        let fx = fixture(&text_args(&[spelling, "hello there"]), true).await;
        let asked = Arc::clone(&fx.asked);
        let (code, stdout) = run(fx).await;
        assert_eq!(code, 0, "{spelling}");
        assert_eq!(stdout, "pong\n", "{spelling}");
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{spelling}");
        assert_eq!(asked[0].prompt, "hello there", "{spelling}");
        assert_eq!(
            asked[0].execution_mode,
            codeagent_plugin_cli_headless_commands::ExecutionMode::Standalone
        );
        assert!(asked[0].cwd.as_ref().unwrap().is_absolute());
        assert_eq!(asked[0].model, None);
        assert_eq!(asked[0].agent, None);
        assert_eq!(asked[0].permission_mode, None);
        assert_eq!(asked[0].system_prompt, None);
        assert_eq!(asked[0].allowed_tools, None);
        assert!(asked[0].disallowed_tools.is_empty());
    }
}

#[tokio::test]
async fn sdv_print_requires_a_prompt() {
    for args in [vec!["-p"], vec!["-p", "   "]] {
        let fx = fixture(&text_args(&args), true).await;
        let (code, _) = run(fx).await;
        assert_eq!(code, 1, "{args:?}");
    }
}

#[tokio::test]
async fn sdv_print_options_are_forwarded_to_the_runtime() {
    let fx = fixture(
        &text_args(&[
            "-p",
            "hi",
            "--model",
            "acme/llm-x",
            "--agent",
            "reviewer",
            "--permission-mode",
            "plan",
            "--system-prompt",
            "Be terse.",
            "--allowed-tools",
            "Read, Write",
            "--disallowed-tools",
            "Bash",
            "--add-dir",
            "/tmp/first, /tmp/second",
            "--replay-user-messages",
        ]),
        true,
    )
    .await;
    let asked = Arc::clone(&fx.asked);
    let (code, stdout) = run(fx).await;
    assert_eq!(code, 0);
    assert_eq!(stdout, "hi\n\npong\n");
    let asked = asked.lock().unwrap();
    assert_eq!(asked[0].model, Some(("acme".into(), "llm-x".into())));
    assert_eq!(asked[0].agent.as_deref(), Some("reviewer"));
    assert_eq!(asked[0].permission_mode, Some(PermissionMode::Plan));
    assert_eq!(asked[0].system_prompt.as_deref(), Some("Be terse."));
    assert_eq!(
        asked[0].allowed_tools,
        Some(vec!["Read".to_owned(), "Write".to_owned()])
    );
    assert_eq!(asked[0].disallowed_tools, vec!["Bash".to_owned()]);
    assert_eq!(
        asked[0].additional_directories,
        [
            std::path::PathBuf::from("/tmp/first"),
            std::path::PathBuf::from("/tmp/second")
        ]
    );
}

#[tokio::test]
async fn sdv_print_reads_the_system_prompt_from_a_file_and_accepts_the_tools_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("system.txt");
    std::fs::write(&file, "From a file.").unwrap();
    let path = file.to_string_lossy().into_owned();
    let fx = fixture(
        &text_args(&["-p", "hi", "--system-prompt-file", &path, "--tools", "Read"]),
        true,
    )
    .await;
    let asked = Arc::clone(&fx.asked);
    let (code, _) = run(fx).await;
    assert_eq!(code, 0);
    let asked = asked.lock().unwrap();
    assert_eq!(asked[0].system_prompt.as_deref(), Some("From a file."));
    assert_eq!(asked[0].allowed_tools, Some(vec!["Read".to_owned()]));
}

#[tokio::test]
async fn sdv_print_rejects_invalid_option_combinations() {
    let fx = fixture(&[], true).await;
    for invalid in [
        vec!["-p", "hi", "--execution-mode", "unknown"],
        vec![
            "-p",
            "hi",
            "--execution-mode",
            "standalone",
            "--sdk-url",
            "http://127.0.0.1:8765",
        ],
        vec!["-p", "hi", "--model", "llm-x"],
        vec!["-p", "hi", "--model", "acme/"],
        vec!["-p", "hi", "--agent", "   "],
        vec!["-p", "hi", "--permission-mode", "unknown"],
        vec![
            "-p",
            "hi",
            "--system-prompt",
            "a",
            "--system-prompt-file",
            "b",
        ],
        vec!["-p", "hi", "--tools", "Read", "--allowed-tools", "Write"],
        vec!["-p", "hi", "--system-prompt"],
    ] {
        assert!(validate(&fx, &invalid).is_err(), "{invalid:?}");
    }
}

/// SDV: Execution location follows explicit mode and endpoint choices.
#[tokio::test]
async fn sdv_shared_execution_is_explicit_or_implied_by_an_endpoint() {
    for args in [
        vec!["-p", "hi", "--execution-mode", "shared"],
        vec!["-p", "hi", "--sdk-url", "http://127.0.0.1:8765"],
    ] {
        let fx = fixture(&text_args(&args), true).await;
        let asked = fx.asked.clone();
        assert_eq!(run(fx).await.0, 0);
        assert_eq!(
            asked.lock().unwrap()[0].execution_mode,
            codeagent_plugin_cli_headless_commands::ExecutionMode::Shared
        );
    }
}

#[tokio::test]
async fn sdv_print_does_not_register_options_without_create_or_run_fields() {
    let fx = fixture(&[], true).await;
    for unsupported in [
        vec!["-p", "hi", "--fallback-model", "acme/backup"],
        vec!["-p", "hi", "--thinking", "extended"],
        vec!["-p", "hi", "--max-turns", "2"],
        vec!["-p", "hi", "--max-budget-usd", "1"],
        vec!["-p", "hi", "--task-budget", "10"],
        vec!["-p", "hi", "--json-schema", "{}"],
    ] {
        assert!(validate(&fx, &unsupported).is_err(), "{unsupported:?}");
    }
}

#[tokio::test]
async fn sdv_print_accepts_all_session_permission_modes() {
    for (name, expected) in [
        ("default", PermissionMode::Default),
        ("plan", PermissionMode::Plan),
        ("acceptEdits", PermissionMode::AcceptEdits),
        ("bypassPermissions", PermissionMode::BypassPermissions),
        ("dontAsk", PermissionMode::DontAsk),
        ("auto", PermissionMode::Auto),
    ] {
        let fx = fixture(&text_args(&["-p", "hi", "--permission-mode", name]), true).await;
        let asked = Arc::clone(&fx.asked);
        let (code, _) = run(fx).await;
        assert_eq!(code, 0, "{name}");
        assert_eq!(asked.lock().unwrap()[0].permission_mode, Some(expected));
    }
}

#[tokio::test]
async fn sdv_print_reports_a_failed_run() {
    struct Failing;
    impl HeadlessBackend for Failing {
        fn run(&self, _: HeadlessRequest) -> HeadlessRun {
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
        CmdlineHostConfig::new(text_args(&["-p", "hi"]), exit, ready),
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
    let fx = fixture(&text_args(&["-p", "hi"]), false).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
}
