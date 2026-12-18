//! 已启用的插件携带的技能、命令和子代理被登记到各自的目录。

use codeagent_plugin_command_management::CommandCatalog;
use codeagent_plugin_plugin_management::{
    ComponentCatalogs, PluginCatalog, PluginConfig, PluginManagementPlugin, SharedPluginCatalog,
};
use codeagent_plugin_skill_management::SkillCatalog;
use codeagent_plugin_subagent_management::{AgentCatalog, SubagentConfig};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, ServiceVisibility,
};
use plugin_management_contracts::{
    AddMarketplaceRequest, InstallRequest, PluginExtensionBackend, PluginExtensionFailure,
    PluginExtensionFuture, PluginExtensionReport, PluginExtensionSource, PluginExtensionStage,
    PluginListFilter, PluginManagementService, PluginScope, RemoveRequest,
};
use skill_command_contracts::{
    CommandCatalogService, ExtensionError, SkillCatalogService, SkillState,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subagent_management_contracts::{AgentSource, SubagentCatalogService};

struct Fixture {
    _directory: tempfile::TempDir,
    project: PathBuf,
    other: PathBuf,
    service: PluginManagementService,
    skills: Arc<SkillCatalogService>,
    commands: Arc<CommandCatalogService>,
    agents: Arc<SubagentCatalogService>,
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

async fn fixture() -> Fixture {
    build_fixture(false).await
}

/// 与 [`fixture`] 相同，另外在用户级目录里放一份名为 `reviewer` 的本地子代理，
/// 与插件携带的子代理同名。
async fn fixture_with_a_local_reviewer() -> Fixture {
    build_fixture(true).await
}

async fn build_fixture(local_reviewer: bool) -> Fixture {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    let other = directory.path().join("other");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&other).unwrap();
    let user_agents = directory.path().join("user-agents");
    if local_reviewer {
        write(
            &user_agents,
            "reviewer.md",
            "---\nname: reviewer\ndescription: My own reviewer\n---\nYou review my changes.\n",
        );
    }
    let team = directory.path().join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{"name":"team","owner":{"name":"Platform"},"plugins":[{"name":"toolkit"}]}"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit"}"#,
    );
    write(
        &team,
        "plugins/toolkit/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review changes\n---\nReview the changes.\n",
    );
    write(
        &team,
        "plugins/toolkit/commands/deploy.md",
        "---\ndescription: Deploy the service\n---\nDeploy.\n",
    );
    write(
        &team,
        "plugins/toolkit/agents/reviewer.md",
        "---\nname: reviewer\ndescription: Reviews changes\n---\nYou review changes.\n",
    );
    write(
        &team,
        "plugins/toolkit/agents/nested/agent.md",
        "---\nname: nested-agent\ndescription: Nested agent\n---\nNested agent prompt.\n",
    );
    write(
        &team,
        "plugins/toolkit/agents/nested/deep/reader.md",
        "---\nname: deep-reader\ndescription: Deep reader\n---\nDeep reader prompt.\n",
    );
    let skills = Arc::new(SkillCatalogService::new(SkillCatalog::new(None)));
    let commands = Arc::new(CommandCatalogService::new(CommandCatalog::new()));
    let agents = Arc::new(SubagentCatalogService::new(if local_reviewer {
        AgentCatalog::load(&SubagentConfig::new(
            &user_agents,
            directory.path().join("unused-project-agents"),
        ))
    } else {
        AgentCatalog::new()
    }));
    let catalogs = ComponentCatalogs {
        skills: Some(skills.clone()),
        commands: Some(commands.clone()),
        agents: Some(agents.clone()),
        mcp: None,
        extensions: Default::default(),
    };
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let service = PluginManagementService::new(SharedPluginCatalog(Arc::new(PluginCatalog::new(
        config, None, catalogs,
    ))));
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    Fixture {
        _directory: directory,
        project,
        other,
        service,
        skills,
        commands,
        agents,
    }
}

async fn install(fixture: &Fixture, scope: PluginScope, directory: Option<&Path>) {
    fixture
        .service
        .install(&InstallRequest {
            plugin_id: "toolkit".to_owned(),
            marketplace: None,
            version: None,
            scope,
            directory: directory.map(Path::to_path_buf),
        })
        .await
        .unwrap();
}

fn skill_names(
    result: Result<Vec<skill_command_contracts::SkillSummary>, ExtensionError>,
) -> Vec<String> {
    let mut names: Vec<String> = result
        .unwrap()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn an_installed_plugin_contributes_namespaced_skills_and_commands() {
    let fixture = fixture().await;
    assert!(skill_names(fixture.skills.list()).is_empty());
    install(&fixture, PluginScope::User, None).await;

    assert_eq!(
        skill_names(fixture.skills.list_at(Some(&fixture.project))),
        ["toolkit:review"]
    );
    assert_eq!(
        skill_names(fixture.skills.list_at(Some(&fixture.other))),
        ["toolkit:review"]
    );
    let definition = fixture.skills.get("toolkit:review").unwrap();
    assert_eq!(definition.summary.scope.as_str(), "userPlugin");
    assert_eq!(definition.summary.description, "Review changes");
    // 正文的头尾空白由共享的加载逻辑去掉。
    assert_eq!(definition.content, "Review the changes.");
    assert!(definition.directory.ends_with("review"));
    assert!(definition.directory.join("SKILL.md").is_file());
    assert!(matches!(
        fixture.skills.get("review"),
        Err(ExtensionError::NotFound(_))
    ));
    assert!(matches!(
        fixture.skills.get("other-plugin:review"),
        Err(ExtensionError::NotFound(_))
    ));

    let commands: Vec<String> = fixture
        .commands
        .list()
        .unwrap()
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(commands, ["toolkit:deploy"]);
    assert_eq!(
        fixture.commands.get("toolkit:deploy").unwrap().content,
        "Deploy."
    );

    // 插件来源的资产由插件维护：状态是锁定的，也不能删除。
    assert!(matches!(
        fixture.skills.set_state("toolkit:review", SkillState::Off),
        Err(ExtensionError::Locked(_))
    ));
    assert!(matches!(
        fixture.commands.remove("toolkit:deploy"),
        Err(ExtensionError::Unsupported(_))
    ));
}

#[tokio::test]
async fn a_disabled_or_uninstalled_plugin_no_longer_contributes() {
    let fixture = fixture().await;
    install(&fixture, PluginScope::User, None).await;
    assert_eq!(skill_names(fixture.skills.list()).len(), 1);

    fixture
        .service
        .remove(&RemoveRequest {
            plugin_id: "toolkit".to_owned(),
            scope: None,
            keep_data: false,
            directory: None,
        })
        .await
        .unwrap();

    assert!(skill_names(fixture.skills.list()).is_empty());
    assert!(fixture.commands.list().unwrap().is_empty());
    assert!(fixture.agents.list().unwrap().is_empty());
}

#[tokio::test]
async fn a_project_installation_only_applies_in_its_project() {
    let fixture = fixture().await;
    install(&fixture, PluginScope::Project, Some(&fixture.project)).await;

    assert_eq!(
        skill_names(fixture.skills.list_at(Some(&fixture.project))),
        ["toolkit:review"]
    );
    assert!(skill_names(fixture.skills.list_at(Some(&fixture.other))).is_empty());
    assert!(
        !fixture
            .commands
            .list_at(Some(&fixture.other))
            .unwrap()
            .iter()
            .any(|command| command.name.starts_with("toolkit:"))
    );
    assert!(
        fixture
            .commands
            .list_at(Some(&fixture.project))
            .unwrap()
            .iter()
            .any(|command| command.name == "toolkit:deploy")
    );
    assert!(matches!(
        fixture
            .skills
            .get_at("toolkit:review", Some(&fixture.other)),
        Err(ExtensionError::NotFound(_))
    ));
}

#[tokio::test]
async fn plugin_subagents_are_registered_under_the_plugin_namespace() {
    let fixture = fixture().await;
    assert!(fixture.agents.list().unwrap().is_empty());
    install(&fixture, PluginScope::User, None).await;

    let agents = fixture.agents.list().unwrap();
    // 与技能和命令相同：名称是 `插件名:名称`，来源是插件。
    let reviewer = agents
        .iter()
        .find(|agent| agent.name == "toolkit:reviewer")
        .expect("the plugin subagent is listed under the plugin namespace");
    assert_eq!(reviewer.source, AgentSource::Plugin);
    assert_eq!(reviewer.system_prompt, "You review changes.");
    let nested = agents
        .iter()
        .find(|agent| agent.name == "toolkit:nested:nested-agent")
        .expect("the nested legacy agent layout is discovered");
    assert_eq!(nested.system_prompt, "Nested agent prompt.");
    let deep = agents
        .iter()
        .find(|agent| agent.name == "toolkit:nested:deep:deep-reader")
        .expect("the deeply nested agent layout is discovered");
    assert_eq!(deep.system_prompt, "Deep reader prompt.");
    assert_eq!(
        fixture.agents.get("toolkit:reviewer").unwrap().description,
        "Reviews changes"
    );
    // 派发时按名称精确查找，不带插件名的名称查不到插件携带的子代理。
    assert!(fixture.agents.get("reviewer").is_err());
    let listed = fixture
        .service
        .list(None, &PluginListFilter::default())
        .await
        .unwrap();
    assert!(
        listed
            .iter()
            .any(|plugin| plugin.id == "toolkit@team" && plugin.mcp_servers.is_empty())
    );
}

#[tokio::test]
async fn a_plugin_subagent_does_not_shadow_a_local_subagent_of_the_same_name() {
    let fixture = fixture_with_a_local_reviewer().await;
    install(&fixture, PluginScope::User, None).await;

    // 插件的子代理与同名的本地子代理各自存在：插件来源的优先级虽然更高，
    // 但两者不再使用同一个名称。
    let names: Vec<String> = fixture
        .agents
        .list()
        .unwrap()
        .into_iter()
        .map(|agent| agent.name)
        .collect();
    assert!(names.contains(&"reviewer".to_owned()), "{names:?}");
    assert!(names.contains(&"toolkit:reviewer".to_owned()), "{names:?}");
    assert_eq!(
        fixture.agents.get("reviewer").unwrap().description,
        "My own reviewer"
    );
    assert_eq!(
        fixture.agents.get("toolkit:reviewer").unwrap().description,
        "Reviews changes"
    );
}

// ---------------------------------------------------------------------------
// 插件扩展：已启用实例、项目目录、晚挂载与退役
// ---------------------------------------------------------------------------

/// 记录每次 reconcile 收到的来源，并可按需返回失败。
#[derive(Clone)]
struct RecordingBackend {
    calls: Arc<std::sync::Mutex<Vec<Vec<PluginExtensionSource>>>>,
    failures: Arc<std::sync::Mutex<Vec<PluginExtensionFailure>>>,
}

impl RecordingBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            failures: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }

    fn sources(&self) -> Vec<Vec<PluginExtensionSource>> {
        self.calls.lock().unwrap().clone()
    }

    fn fail(&self, failure: PluginExtensionFailure) {
        self.failures.lock().unwrap().push(failure);
    }
}

async fn install_extension_plugin(
    service: &PluginManagementService,
    scope: PluginScope,
    directory: Option<&Path>,
) {
    service
        .install(&InstallRequest {
            plugin_id: "toolkit".to_owned(),
            marketplace: None,
            version: None,
            scope,
            directory: directory.map(Path::to_path_buf),
        })
        .await
        .unwrap();
}

impl PluginExtensionBackend for RecordingBackend {
    fn reconcile<'a>(
        &'a self,
        sources: &'a [PluginExtensionSource],
    ) -> PluginExtensionFuture<'a, PluginExtensionReport> {
        self.calls.lock().unwrap().push(sources.to_vec());
        let failures = std::mem::take(&mut *self.failures.lock().unwrap());
        Box::pin(async move {
            let registered = if sources.is_empty() { 0 } else { 1 };
            PluginExtensionReport {
                registered,
                removed: 0,
                skipped: 0,
                failures,
            }
        })
    }
}

struct ExtensionFixture {
    _directory: tempfile::TempDir,
    project: PathBuf,
    catalog: Arc<PluginCatalog>,
    service: PluginManagementService,
    backend: Arc<RecordingBackend>,
    skills: Arc<SkillCatalogService>,
}

/// 市场里只有一个 `toolkit`，扩展服务在挂载前就已经发布。
async fn extension_fixture() -> ExtensionFixture {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let team = directory.path().join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{"name":"team","owner":{"name":"Platform"},"plugins":[{"name":"toolkit"}]}"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit","version":"1.0.0"}"#,
    );
    write(
        &team,
        "plugins/toolkit/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review changes\n---\nReview the changes.\n",
    );
    let skills = Arc::new(SkillCatalogService::new(SkillCatalog::new(None)));
    let backend = RecordingBackend::new();
    let catalogs = ComponentCatalogs {
        skills: Some(Arc::clone(&skills)),
        commands: None,
        agents: None,
        mcp: None,
        extensions: Arc::new(tokio::sync::RwLock::new(Some(Arc::new(
            plugin_management_contracts::PluginExtensionService::new(backend.as_ref().clone()),
        )))),
    };
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let catalog = Arc::new(PluginCatalog::new(config, None, catalogs));
    let service = PluginManagementService::new(SharedPluginCatalog(Arc::clone(&catalog)));
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    ExtensionFixture {
        _directory: directory,
        project,
        catalog,
        service,
        backend,
        skills,
    }
}

#[tokio::test]
async fn only_enabled_instances_reach_the_extension_catalog() {
    let fixture = extension_fixture().await;
    install_extension_plugin(&fixture.service, PluginScope::User, None).await;
    fixture.catalog.reconcile().await;

    let calls = fixture.backend.sources();
    assert_eq!(calls.last().map(|call| call.len()), Some(1));
    assert_eq!(calls.last().unwrap()[0].plugin, "toolkit");

    fixture
        .service
        .remove(&plugin_management_contracts::RemoveRequest {
            plugin_id: "toolkit@team".to_owned(),
            scope: Some(PluginScope::User),
            keep_data: true,
            directory: None,
        })
        .await
        .unwrap();
    fixture.catalog.reconcile().await;
    assert_eq!(fixture.backend.sources().last().map(Vec::len), Some(0));
}

#[tokio::test]
async fn project_directories_are_preserved() {
    let fixture = extension_fixture().await;
    install_extension_plugin(
        &fixture.service,
        PluginScope::Project,
        Some(&fixture.project),
    )
    .await;
    fixture.catalog.reconcile().await;

    let calls = fixture.backend.sources();
    let source = &calls.last().unwrap()[0];
    assert_eq!(source.scope, PluginScope::Project);
    assert_eq!(source.project, Some(normalize(&fixture.project)));
}

/// 与插件管理一致的规范化路径：解析符号链接并去掉 Windows 的 verbatim 前缀。
fn normalize(path: &Path) -> PathBuf {
    let text = fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => PathBuf::from(text),
    }
}

#[tokio::test]
async fn late_mount_is_reconciled() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let team = directory.path().join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{"name":"team","owner":{"name":"Platform"},"plugins":[{"name":"toolkit"}]}"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit","version":"1.0.0"}"#,
    );
    write(
        &team,
        "plugins/toolkit/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review changes\n---\nReview the changes.\n",
    );
    let skills = Arc::new(SkillCatalogService::new(SkillCatalog::new(None)));
    let handle = codeagent_plugin_plugin_management::ExtensionHandle::default();
    let catalogs = ComponentCatalogs {
        skills: Some(Arc::clone(&skills)),
        commands: None,
        agents: None,
        mcp: None,
        extensions: Arc::clone(&handle),
    };
    let config = PluginConfig::new(directory.path().join("root"), &project);
    let catalog = Arc::new(PluginCatalog::new(config, None, catalogs));
    let service = PluginManagementService::new(SharedPluginCatalog(Arc::clone(&catalog)));
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    install_extension_plugin(&service, PluginScope::User, None).await;

    // 服务还没有发布：只登记组件，扩展留在缓存里。
    catalog.reconcile().await;
    assert_eq!(skills.list_at(None).unwrap().len(), 1);
    let backend = RecordingBackend::new();
    *handle.write().await = Some(Arc::new(
        plugin_management_contracts::PluginExtensionService::new(backend.as_ref().clone()),
    ));

    // 轮询发现服务：只对齐扩展，不重复登记技能。
    catalog.reconcile_extensions_from_cache().await;
    assert_eq!(backend.sources().last().map(Vec::len), Some(1));
    assert_eq!(skills.list_at(None).unwrap().len(), 1);
}

#[tokio::test]
async fn full_reconcile_does_not_deadlock() {
    let fixture = extension_fixture().await;
    install_extension_plugin(&fixture.service, PluginScope::User, None).await;

    // 完整 reconcile 持有 `reconciling` 锁并调用扩展服务；轮询路径要先取同一把锁。
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::join!(
            fixture.catalog.reconcile(),
            fixture.catalog.reconcile_extensions_from_cache(),
        );
    })
    .await
    .expect("reconcile and the poller must both finish");

    assert!(!fixture.backend.sources().is_empty());
}

#[tokio::test]
async fn retire_unregisters_plugin_extensions() {
    let fixture = extension_fixture().await;
    install_extension_plugin(&fixture.service, PluginScope::User, None).await;
    fixture.catalog.reconcile().await;

    fixture.catalog.retire().await;
    assert_eq!(fixture.backend.sources().last().map(Vec::len), Some(0));
    assert!(fixture.skills.list_at(None).unwrap().is_empty());
}

#[tokio::test]
async fn retire_continues_after_failed_extension_unload() {
    let fixture = extension_fixture().await;
    install_extension_plugin(&fixture.service, PluginScope::User, None).await;
    fixture.catalog.reconcile().await;
    fixture.backend.fail(PluginExtensionFailure {
        plugin_id: "plugin-extension:toolkit@team:1.0.0:user:abc:extensions/broken.ts".to_owned(),
        plugin: "toolkit".to_owned(),
        version: "1.0.0".to_owned(),
        marketplace: "team".to_owned(),
        scope: "user".to_owned(),
        file: "extensions/a.ts".to_owned(),
        stage: PluginExtensionStage::Unload,
        reason: "unit refused".to_owned(),
    });

    fixture.catalog.retire().await;
    assert_eq!(fixture.backend.sources().last().map(Vec::len), Some(0));
    assert!(fixture.skills.list_at(None).unwrap().is_empty());
    let report = fixture.catalog.last_extension_report().expect("a report");
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].stage, PluginExtensionStage::Unload);
}

// ---------------------------------------------------------------------------
// sidecar 主动登记扩展服务
// ---------------------------------------------------------------------------

/// 新建一个宿主运行时。
fn plugin_runtime() -> Runtime {
    Runtime::new(tokio::runtime::Handle::current())
}

/// 挂载插件管理。可选依赖必须在此之前发布。
async fn mount_plugin_management(
    runtime: &Runtime,
    directory: &Path,
) -> cordis_plugin_sdk::FiberHandle {
    let context = runtime.context();
    let project = directory.join("project");
    fs::create_dir_all(&project).unwrap();
    let config = PluginConfig::new(directory.join("root"), &project);
    context
        .spawn(PreparedPlugin::prepare(PluginManagementPlugin, config).unwrap())
        .await
        .unwrap()
}

/// 把技能目录发布到运行时的测试插件。
struct PublishSkillCatalog(Arc<SkillCatalogService>);

impl Plugin for PublishSkillCatalog {
    type Config = Arc<SkillCatalogService>;
    type Input = Arc<SkillCatalogService>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test-publish-skill-catalog"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let _ = self;
        context
            .provide(Arc::clone(config))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

async fn publish_skill_catalog(runtime: &Runtime, skills: &Arc<SkillCatalogService>) {
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(PublishSkillCatalog(Arc::clone(skills)), Arc::clone(skills))
                .unwrap(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn direct_registration_reconciles_extensions_once() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = plugin_runtime();
    let skills = Arc::new(SkillCatalogService::new(SkillCatalog::new(None)));
    publish_skill_catalog(&runtime, &skills).await;
    let fiber = mount_plugin_management(&runtime, directory.path()).await;

    // 安装一个带技能的插件：插件管理在挂载与安装时各登记一次组件。
    let service = runtime
        .context()
        .reflect()
        .get::<PluginManagementService>(ServiceVisibility::Published)
        .unwrap()
        .expect("plugin management service");
    let team = directory.path().join("team");
    write(
        &team,
        ".cac-plugin/marketplace.json",
        r#"{"name":"team","owner":{"name":"Platform"},"plugins":[{"name":"toolkit"}]}"#,
    );
    write(
        &team,
        "plugins/toolkit/.cac-plugin/plugin.json",
        r#"{"name":"toolkit","version":"1.0.0"}"#,
    );
    write(
        &team,
        "plugins/toolkit/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review changes\n---\nReview the changes.\n",
    );
    service
        .add_marketplace(&AddMarketplaceRequest {
            source: team.to_string_lossy().into_owned(),
            directory: None,
        })
        .await
        .unwrap();
    install_extension_plugin(&service, PluginScope::User, None).await;
    let registered_skills = skills.list_at(None).unwrap().len();
    assert_eq!(registered_skills, 1);

    let backend = RecordingBackend::new();
    service
        .register_extension_service(Arc::new(
            plugin_management_contracts::PluginExtensionService::new(backend.as_ref().clone()),
        ))
        .await
        .unwrap();

    // 只对齐扩展一次，且不重复登记技能。
    assert_eq!(backend.sources().len(), 1);
    assert_eq!(skills.list_at(None).unwrap().len(), 1);

    // 同一个服务句柄仍然可用：插件管理没有因为登记而重启。
    service
        .list(None, &PluginListFilter::default())
        .await
        .unwrap();
    fiber.dispose().await.unwrap();

    // retire 后扩展句柄已清空：再次登记不得重新对齐扩展。
    let before = backend.sources().len();
    service
        .register_extension_service(Arc::new(
            plugin_management_contracts::PluginExtensionService::new(backend.as_ref().clone()),
        ))
        .await
        .unwrap();
    assert_eq!(
        backend.sources().len(),
        before,
        "retire 后不得重新登记扩展服务"
    );
}

#[tokio::test]
async fn version_is_normalized() {
    for (recorded, expected) in [
        ("1.0", "1.0.0"),
        ("1", "1.0.0"),
        ("1.2", "1.2.0"),
        ("1.0.0-alpha.1", "1.0.0-alpha.1"),
        ("1.0.0+build.5", "1.0.0+build.5"),
        ("1.0.0-alpha.1+build.5", "1.0.0-alpha.1+build.5"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let team = directory.path().join("team");
        write(
            &team,
            ".cac-plugin/marketplace.json",
            r#"{"name":"team","owner":{"name":"Platform"},"plugins":[{"name":"toolkit","version":"1.0.0"}]}"#,
        );
        write(
            &team,
            "plugins/toolkit/.cac-plugin/plugin.json",
            r#"{"name":"toolkit","version":"1.0.0"}"#,
        );
        let backend = RecordingBackend::new();
        let catalogs = ComponentCatalogs {
            extensions: Arc::new(tokio::sync::RwLock::new(Some(Arc::new(
                plugin_management_contracts::PluginExtensionService::new(backend.as_ref().clone()),
            )))),
            ..Default::default()
        };
        let config = PluginConfig::new(directory.path().join("root"), &project);
        let catalog = Arc::new(PluginCatalog::new(config, None, catalogs));
        let service = PluginManagementService::new(SharedPluginCatalog(Arc::clone(&catalog)));
        service
            .add_marketplace(&AddMarketplaceRequest {
                source: team.to_string_lossy().into_owned(),
                directory: None,
            })
            .await
            .unwrap();
        install_extension_plugin(&service, PluginScope::User, None).await;

        // 模拟旧安装记录里的简写版本。
        let records_path = directory.path().join("root").join("installed_plugins.json");
        let mut records: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&records_path).unwrap()).unwrap();
        records["plugins"]["toolkit@team"][0]["version"] = serde_json::json!(recorded);
        fs::write(&records_path, records.to_string()).unwrap();

        catalog.reconcile().await;
        let sources = backend.sources();
        assert_eq!(
            sources.last().unwrap()[0].version,
            expected,
            "recorded {recorded}"
        );
    }
}
