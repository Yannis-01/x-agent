//! The `agents` commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_agent_commands::{
    AgentBackend, AgentCommandGroupPlugin, AgentHostPlugin, AgentLease, AgentOpen, AgentService,
    Factory,
};
use cordis_plugin_sdk::{Context, Runtime};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentFields, AgentProvider,
    AgentProviderId, AgentScan, AgentSource, SubagentCatalogBackend,
    SubagentCatalogService as CatalogService,
};

/// A fake agent catalog that records the calls it receives.
#[derive(Clone, Default)]
struct FakeCatalog {
    calls: Arc<Mutex<Vec<String>>>,
}

fn definition(name: &str) -> AgentDefinition {
    AgentDefinition {
        name: name.into(),
        description: "a sample agent".into(),
        source: AgentSource::User,
        path: format!("/agents/{name}.md"),
        system_prompt: "You are sample.".into(),
        config: AgentConfig::default(),
    }
}

impl SubagentCatalogBackend for FakeCatalog {
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        self.calls.lock().unwrap().push("list".into());
        Ok(vec![definition("reviewer")])
    }
    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.calls.lock().unwrap().push(format!("get:{name}"));
        if name == "reviewer" {
            Ok(definition(name))
        } else {
            Err(AgentCatalogError::NotFound(name.into()))
        }
    }
    fn create(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("create:{name}:{}:{:?}", source.as_str(), fields.description));
        let mut agent = definition(name);
        agent.description = fields.description.clone().unwrap_or_default();
        Ok(agent)
    }
    fn update(
        &self,
        _source: AgentSource,
        name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Ok(definition(name))
    }
    fn remove(&self, source: AgentSource, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove:{name}:{}", source.as_str()));
        Ok(definition(name))
    }
    fn register_provider(&self, _provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        0
    }
    fn unregister_provider(&self, _id: AgentProviderId) {}
    fn rescan(&self, _sources: &[AgentSource]) -> Result<AgentScan, AgentCatalogError> {
        Ok(AgentScan {
            found: Vec::new(),
            skipped: Vec::new(),
        })
    }
}

struct FakeHost {
    catalog: FakeCatalog,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl AgentBackend for FakeHost {
    fn open(&self) -> AgentOpen {
        let service = Arc::new(CatalogService::new(self.catalog.clone()));
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(AgentLease::new(service, retire)) })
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
            catalog: FakeCatalog { calls: Arc::clone(&calls) },
            closed: Arc::clone(&closed),
        });
        root.plugin(AgentHostPlugin, host as Arc<dyn AgentBackend>).await.unwrap();
    }
    Factory
        .activate(&root, AgentCommandGroupPlugin, ())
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
async fn sdv_agents_group_registers_every_command() {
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
    for id in ["agents.list", "agents.show", "agents.add", "agents.delete"] {
        assert!(ids.contains(&id.to_owned()), "{id}");
    }
}

#[tokio::test]
async fn sdv_agents_list_calls_the_catalog_and_retires_the_mount() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["agents", "list"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("reviewer"));
    assert_eq!(*calls.lock().unwrap(), vec!["list".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_agents_add_creates_a_user_definition() {
    let (_, _, stdout, exit, calls, _) = fixture(
        &[
            "agents", "add", "writer", "--description", "writes", "--system-prompt", "You write.",
        ],
        true,
    )
    .await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("Created writer (user)"));
    assert_eq!(
        *calls.lock().unwrap(),
        vec!["create:writer:user:Some(\"writes\")".to_owned()]
    );
}

#[tokio::test]
async fn sdv_agents_delete_passes_the_scope() {
    let (_, _, _, exit, calls, _) = fixture(&["agents", "delete", "writer", "--scope", "project"], true).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 0);
    assert_eq!(*calls.lock().unwrap(), vec!["remove:writer:project".to_owned()]);
}

#[tokio::test]
async fn sdv_agents_rejects_invalid_input() {
    let (root, registry, _, _, _, _) = fixture(&[], false).await;
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    for invalid in [
        vec!["agents", "show"],
        vec!["agents", "delete"],
        vec!["agents", "add", "writer"],
        vec!["agents", "add", "writer", "--description", "x", "--system-prompt", "y", "--scope", "builtin"],
    ] {
        let args: Vec<OsString> = invalid.iter().map(OsString::from).collect();
        let parsed = match InvocationParser::parse(&args, &specs, OutputFormat::Text) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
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
async fn sdv_agents_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["agents", "list"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}
