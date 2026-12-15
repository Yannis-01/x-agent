//! The `skills` commands in a real CLI runtime.
use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use cli_framework::{CliConfig, CliPlugin, InvocationParser, Output, OutputFormat};
use cmdline_contracts::{AppExit, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_skill_commands::{
    Factory, SkillBackend, SkillCommandGroupPlugin, SkillHostPlugin, SkillLease, SkillOpen,
    SkillService,
};
use cordis_plugin_sdk::{Context, Runtime};
use skill_command_contracts::{
    ExtensionError, ExtensionProviderId, ExtensionScope, SkillCatalogBackend,
    SkillCatalogService as CatalogService, SkillDefinition, SkillProvider, SkillState, SkillSummary,
};

#[derive(Clone, Default)]
struct FakeCatalog {
    calls: Arc<Mutex<Vec<String>>>,
}

fn summary(name: &str) -> SkillSummary {
    SkillSummary {
        name: name.into(),
        description: "a sample skill".into(),
        when_to_use: None,
        version: None,
        scope: ExtensionScope::User,
        state: SkillState::On,
        path: format!("/skills/{name}/SKILL.md"),
        is_bundle: true,
        fields: Default::default(),
    }
}

impl SkillCatalogBackend for FakeCatalog {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.calls.lock().unwrap().push("list".into());
        Ok(vec![summary("review")])
    }
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.calls.lock().unwrap().push(format!("get:{name}"));
        Ok(SkillDefinition {
            summary: summary(name),
            content: "Review the code.".into(),
            directory: std::path::PathBuf::from("/skills/review"),
        })
    }
    fn get_in_scope(&self, name: &str, _scope: ExtensionScope) -> Result<SkillDefinition, ExtensionError> {
        Ok(SkillDefinition {
            summary: summary(name),
            content: String::new(),
            directory: std::path::PathBuf::from("/skills/review"),
        })
    }
    fn remove_in_scope(&self, name: &str, scope: ExtensionScope) -> Result<bool, ExtensionError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove_in_scope:{name}:{}", scope.as_str()));
        Ok(true)
    }
    fn register_provider(&self, _provider: Arc<dyn SkillProvider>) -> ExtensionProviderId {
        0
    }
    fn unregister_provider(&self, _id: ExtensionProviderId) {}
    fn load(&self, _name: &str) -> Result<String, ExtensionError> {
        Ok("Review the code.".into())
    }
    fn set_enabled(&self, _name: &str, _enabled: bool) -> Result<SkillSummary, ExtensionError> {
        Ok(summary("review"))
    }
    fn retire(&self) {}
}

struct FakeHost {
    catalog: FakeCatalog,
    closed: Arc<Mutex<Vec<bool>>>,
}

impl SkillBackend for FakeHost {
    fn open(&self) -> SkillOpen {
        let service = Arc::new(CatalogService::new(self.catalog.clone()));
        let closed = self.closed.clone();
        let retire = Box::pin(async move {
            closed.lock().unwrap().push(true);
            Ok(())
        });
        Box::pin(async move { Ok(SkillLease::new(service, retire)) })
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
        root.plugin(SkillHostPlugin, host as Arc<dyn SkillBackend>).await.unwrap();
    }
    Factory
        .activate(&root, SkillCommandGroupPlugin, ())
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
async fn sdv_skills_group_registers_every_command() {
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
    for id in ["skills.list", "skills.show", "skills.delete"] {
        assert!(ids.contains(&id.to_owned()), "{id}");
    }
    assert!(!ids.iter().any(|id| id == "skills.add"));
}

#[tokio::test]
async fn sdv_skills_list_calls_the_catalog_and_retires_the_mount() {
    let (_, _, stdout, exit, calls, closed) = fixture(&["skills", "list"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    assert!(out.contains("review"));
    assert_eq!(*calls.lock().unwrap(), vec!["list".to_owned()]);
    assert_eq!(*closed.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn sdv_skills_json_prints_the_data_document() {
    let (_, _, stdout, exit, _, _) = fixture(&["skills", "list", "--json"], true).await;
    let (code, out) = run(stdout, exit).await;
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(value["skills"][0]["name"], "review");
}

#[tokio::test]
async fn sdv_skills_delete_passes_the_scope() {
    let (_, _, _, exit, calls, _) = fixture(&["skills", "delete", "review", "--scope", "project"], true).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 0);
    assert_eq!(*calls.lock().unwrap(), vec!["remove_in_scope:review:project".to_owned()]);
}

#[tokio::test]
async fn sdv_skills_scope_global_maps_to_the_user_scope() {
    let (_, _, _, exit, calls, _) =
        fixture(&["skills", "delete", "review", "--scope", "global"], true).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 0);
    assert_eq!(*calls.lock().unwrap(), vec!["remove_in_scope:review:user".to_owned()]);
}

#[tokio::test]
async fn sdv_skills_rejects_a_missing_name() {
    let (root, registry, _, _, _, _) = fixture(&[], false).await;
    let specs = registry.call(|registry, _| registry.list()).unwrap();
    for invalid in [vec!["skills", "show"], vec!["skills", "delete"]] {
        let args: Vec<OsString> = invalid.iter().map(OsString::from).collect();
        assert!(
            InvocationParser::parse(&args, &specs, OutputFormat::Text).is_err(),
            "{invalid:?}"
        );
    }
    let _ = root;
}

#[tokio::test]
async fn sdv_skills_without_the_host_fails() {
    let (_, _, _, exit, _, _) = fixture(&["skills", "list"], false).await;
    let (code, _) = run(Captured::default(), exit).await;
    assert_eq!(code, 2);
}
