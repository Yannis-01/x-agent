//! The `mcp` commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_mcp_commands::{
    Factory, McpBackend, McpCommandGroupPlugin, McpHostPlugin, McpLease, McpOpen,
};
use cordis_plugin_sdk::{Context, Runtime};
use mcp_contracts::{
    ElicitationAction, McpAddOutcome, McpAddRequest, McpBackend as CatalogBackend, McpElicitation,
    McpError, McpFuture, McpRemovedServer, McpScope, McpServerState, McpServerStatus,
    McpServerSummary, McpService as CatalogService, McpToolInfo, McpTransport,
};
use serde_json::Value;

/// A fake MCP client that records the calls it receives.
#[derive(Clone, Default)]
struct FakeMcp {
    calls: Arc<Mutex<Vec<String>>>,
}

fn status(name: &str) -> McpServerStatus {
    McpServerStatus {
        name: name.into(),
        state: McpServerState::Connected,
        error: None,
        scope: McpScope::User,
        origin: None,
        transport: Some(McpTransport::Stdio),
        config_path: None,
        tools: Vec::new(),
        authenticated: None,
        capabilities: Default::default(),
    }
}

impl CatalogBackend for FakeMcp {
    fn connected_servers(&self) -> Vec<McpServerSummary> {
        Vec::new()
    }
    fn servers(&self) -> McpFuture<'_, Vec<McpServerStatus>> {
        self.calls.lock().unwrap().push("servers".into());
        Box::pin(async { Ok(vec![status("sample")]) })
    }
    fn add(&self, request: McpAddRequest) -> McpFuture<'_, McpAddOutcome> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("add:{}", request.name));
        let name = request.name.clone();
        Box::pin(async move {
            Ok(McpAddOutcome {
                status: status(&name),
                existed: false,
            })
        })
    }
    fn remove(&self, name: &str, scope: Option<McpScope>) -> McpFuture<'_, McpRemovedServer> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove:{name}:{scope:?}"));
        let name = name.to_owned();
        let scope = scope.unwrap_or(McpScope::User);
        Box::pin(async move {
            Ok(McpRemovedServer {
                name,
                scope,
                config_path: None,
            })
        })
    }
    fn connect(&self, name: &str) -> McpFuture<'_, McpServerStatus> {
        self.calls.lock().unwrap().push(format!("connect:{name}"));
        let name = name.to_owned();
        Box::pin(async move { Ok(status(&name)) })
    }
    fn disconnect(&self, name: &str) -> McpFuture<'_, McpServerStatus> {
        let name = name.to_owned();
        Box::pin(async move { Ok(status(&name)) })
    }
    fn disconnect_all(&self) -> McpFuture<'_, usize> {
        Box::pin(async { Ok(0) })
    }
    fn tools(&self) -> McpFuture<'_, Vec<McpToolInfo>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn refresh_tools(&self, server: &str) -> McpFuture<'_, Vec<McpToolInfo>> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("refresh_tools:{server}"));
        Box::pin(async { Ok(Vec::new()) })
    }
    fn call_tool(
        &self,
        _server: &str,
        _tool: &str,
        _arguments: Value,
    ) -> McpFuture<'_, mcp_contracts::McpToolResult> {
        Box::pin(async { Err(McpError::Unsupported("unused".into())) })
    }
    fn elicitations(&self) -> McpFuture<'_, Vec<McpElicitation>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn reply_elicitation(
        &self,
        _server: &str,
        _elicitation_id: Option<&str>,
        _action: ElicitationAction,
        _content: Option<Value>,
    ) -> McpFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct FakeHost {
    mcp: FakeMcp,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl McpBackend for FakeHost {
    fn open(&self) -> McpOpen {
        let service = Arc::new(CatalogService::new(self.mcp.clone()));
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(McpLease::new(service, retire)) })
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
    let calls = Arc::new(Mutex::new(Vec::new()));
    let closed = Arc::new(Mutex::new(Vec::new()));
    if with_host {
        let host = Arc::new(FakeHost {
            mcp: FakeMcp {
                calls: Arc::clone(&calls),
            },
            closed: Arc::clone(&closed),
        });
        root.plugin(McpHostPlugin, host as Arc<dyn McpBackend>)
            .await
            .unwrap();
    }
    Factory
        .activate(&root, McpCommandGroupPlugin, ())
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
async fn sdv_mcp_group_registers_every_command() {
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
    for id in [
        "mcp.list",
        "mcp.get",
        "mcp.remove",
        "mcp.add_json",
        "mcp.refresh",
    ] {
        assert!(ids.contains(&id.to_owned()), "{id}");
    }
    // The AI Market is not integrated, so `mcp add` is not registered.
    assert!(
        !ids.iter()
            .any(|id| id == "mcp.serve" || id == "mcp.add" || id == "mcp.reset_project_choices")
    );
}

#[tokio::test]
async fn sdv_mcp_list_calls_the_service_and_retires_the_mount() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["mcp", "list"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("sample"));
    assert_eq!(*calls.lock().unwrap(), vec!["servers".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_mcp_add_json_passes_the_transport_and_scope() {
    let (_, _, stdout, exit, calls, _) = fixture(
        &[
            "mcp",
            "add-json",
            "sample",
            r#"{"type":"stdio","command":"run"}"#,
            "--scope",
            "project",
        ],
        true,
    )
    .await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("Added sample"));
    assert_eq!(*calls.lock().unwrap(), vec!["add:sample".to_owned()]);
}

#[tokio::test]
async fn sdv_mcp_remove_passes_the_scope() {
    let (_, _, _, exit, calls, _) =
        fixture(&["mcp", "remove", "sample", "--scope", "local"], true).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 0);
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["remove:sample:Some(Local)".to_owned()]
    );
}

#[tokio::test]
async fn sdv_mcp_refresh_reconnects_and_refreshes_each_server() {
    let (_, _, _, exit, calls, _) = fixture(&["mcp", "refresh"], true).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 0);
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            "servers".to_owned(),
            "connect:sample".to_owned(),
            "refresh_tools:sample".to_owned()
        ]
    );
}

#[tokio::test]
async fn sdv_mcp_rejects_an_invalid_scope_or_json() {
    let (root, registry, _, _, _, _) = fixture(&[], false).await;
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    // The parser rejects a missing required positional before the backend runs.
    for invalid in [vec!["mcp", "get"]] {
        let args: Vec<OsString> = invalid.iter().map(OsString::from).collect();
        assert!(
            InvocationParser::parse(&args, &specs, OutputFormat::Text).is_err(),
            "{invalid:?}"
        );
    }
    // The backend rejects an unknown scope and a malformed transport definition.
    for invalid in [
        vec!["mcp", "remove", "sample", "--scope", "enterprise"],
        vec!["mcp", "add-json", "sample", "{not json}"],
    ] {
        let args: Vec<OsString> = invalid.iter().map(OsString::from).collect();
        let parsed = InvocationParser::parse(&args, &specs, OutputFormat::Text).unwrap();
        let result = registry
            .call(|registry, _| registry.find(&parsed.intent.id))
            .unwrap()
            .unwrap()
            .validate(&root, &parsed.intent)
            .unwrap();
        assert!(result.is_err(), "{invalid:?}");
    }
}

#[tokio::test]
async fn sdv_mcp_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["mcp", "list"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}
