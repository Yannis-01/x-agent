//! The `permission` commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_permission_commands::{
    Factory, PermissionBackend, PermissionCommandGroupPlugin, PermissionHostPlugin,
    PermissionReply, PermissionRequest, PermissionRun, RuleItem,
};
use cordis_plugin_sdk::{Context, Runtime};
use serde_json::Value;

/// Answers every request with a fixed reply and remembers what was asked.
#[derive(Clone, Default)]
struct Backend {
    asked: Arc<Mutex<Vec<PermissionRequest>>>,
}

impl PermissionBackend for Backend {
    fn execute(&self, request: PermissionRequest) -> PermissionRun {
        self.asked.lock().unwrap().push(request.clone());
        let reply = match request {
            PermissionRequest::Modes { .. } => PermissionReply::Modes {
                modes: vec![
                    Mode("default", "Default").into(),
                    Mode("plan", "Plan Mode").into(),
                ],
            },
            PermissionRequest::Rules { .. } => PermissionReply::Rules { rules: Vec::new() },
            PermissionRequest::DeleteRule { rule, .. } => PermissionReply::Deleted {
                raw_rule: rule.raw(),
            },
            PermissionRequest::AddRule { rule, .. } => PermissionReply::Added {
                rule: RuleItem {
                    source: "localSettings".into(),
                    behavior: rule.behavior,
                    raw_rule: rule.raw(),
                    editable: true,
                },
            },
        };
        Box::pin(async move { Ok(reply) })
    }
}

struct Mode(&'static str, &'static str);

impl From<Mode> for codeagent_plugin_cli_permission_commands::ModeInfo {
    fn from(mode: Mode) -> Self {
        Self {
            mode: mode.0.to_owned(),
            label: mode.1.to_owned(),
        }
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
    asked: Arc<Mutex<Vec<PermissionRequest>>>,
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
        let shared: Arc<dyn PermissionBackend> = Arc::new(backend.clone());
        root.plugin(PermissionHostPlugin, shared).await.unwrap();
    }
    Factory
        .activate(&root, PermissionCommandGroupPlugin, ())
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

fn intent(fx: &Fixture, args: &[&str]) -> Result<cmdline_contracts::CommandIntent, String> {
    let specs = fx.registry.call(|registry, _| registry.list()).unwrap();
    let args = args.iter().map(OsString::from).collect::<Vec<_>>();
    InvocationParser::parse(&args, &specs, OutputFormat::Text)
        .map(|parsed| parsed.intent)
        .map_err(|error| error.error.to_string())
}

fn validate(fx: &Fixture, args: &[&str]) -> Result<(), String> {
    intent(fx, args).and_then(|intent| {
        fx.registry
            .call(|registry, _| registry.find(&intent.id))
            .unwrap()
            .unwrap()
            .validate(&fx.root, &intent)
            .unwrap()
            .map_err(|error| error.to_string())
    })
}

async fn run(fx: Fixture) -> (u8, Value) {
    let code = tokio::time::timeout(std::time::Duration::from_secs(5), fx.exit)
        .await
        .unwrap()
        .unwrap();
    let stdout = fx.stdout.0.lock().unwrap().clone();
    (code, serde_json::from_slice(&stdout).unwrap_or(Value::Null))
}

fn text(stdout: &[u8]) -> String {
    String::from_utf8(stdout.to_vec()).unwrap()
}

#[tokio::test]
async fn sdv_permission_group_registers_four_commands() {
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
    assert_eq!(
        ids,
        [
            "permission.add_rule",
            "permission.delete_rule",
            "permission.modes",
            "permission.rules"
        ]
    );
}

#[tokio::test]
async fn sdv_permission_commands_check_their_arguments() {
    let fx = fixture(&[], false).await;
    for valid in [
        vec!["permission", "modes"],
        vec!["permission", "rules", "--behavior", "deny"],
        vec![
            "permission",
            "add-rule",
            "--tool",
            "Bash",
            "--behavior",
            "allow",
        ],
        vec![
            "permission",
            "delete-rule",
            "--tool",
            "Bash",
            "--content",
            "git status",
            "--behavior",
            "ask",
            "--source",
            "user",
            "--directory",
            "D:/project",
        ],
    ] {
        let checked = validate(&fx, &valid);
        assert!(checked.is_ok(), "{valid:?}: {:?}", checked.err());
    }
    for invalid in [
        vec!["permission", "add-rule", "--behavior", "allow"],
        vec!["permission", "add-rule", "--tool", "Bash"],
        vec![
            "permission",
            "add-rule",
            "--tool",
            "Bash",
            "--behavior",
            "maybe",
        ],
        vec![
            "permission",
            "delete-rule",
            "--tool",
            "Bash",
            "--behavior",
            "ask",
            "--source",
            "builtin",
        ],
        vec!["permission", "rules", "--behavior", "no"],
    ] {
        assert!(validate(&fx, &invalid).is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn sdv_permission_rules_reaches_the_host_backend() {
    let fx = fixture(&["permission", "rules", "--behavior", "allow"], true).await;
    let asked = fx.asked.clone();
    let (code, _) = run(fx).await;
    assert_eq!(code, 0);
    assert_eq!(
        *asked.lock().unwrap(),
        [PermissionRequest::Rules {
            directory: None,
            behavior: Some(codeagent_plugin_cli_permission_commands::Behavior::Allow),
        }]
    );
}

#[tokio::test]
async fn sdv_permission_add_rule_reports_the_stored_rule() {
    let fx = fixture(
        &[
            "permission",
            "add-rule",
            "--tool",
            "Bash",
            "--content",
            "git status",
            "--behavior",
            "allow",
        ],
        true,
    )
    .await;
    let stdout = fx.stdout.clone();
    let (code, _) = run(fx).await;
    assert_eq!(code, 0);
    assert_eq!(text(&stdout.0.lock().unwrap()), "Added Bash(git status)\n");
}

#[tokio::test]
async fn sdv_permission_without_the_permission_plugin_fails() {
    let fx = fixture(&["permission", "modes"], false).await;
    let (code, _) = run(fx).await;
    assert_eq!(code, 2);
}
