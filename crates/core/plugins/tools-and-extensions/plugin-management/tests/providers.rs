//! 已启用的插件携带的技能、命令和子代理被登记到各自的目录。

use codeagent_plugin_command_management::CommandCatalog;
use codeagent_plugin_plugin_management::{
    ComponentCatalogs, PluginCatalog, PluginConfig, SharedPluginCatalog,
};
use codeagent_plugin_skill_management::SkillCatalog;
use codeagent_plugin_subagent_management::{AgentCatalog, SubagentConfig};
use plugin_management_contracts::{
    AddMarketplaceRequest, InstallRequest, PluginListFilter, PluginManagementService, PluginScope,
    RemoveRequest,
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
