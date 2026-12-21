//! `server.reload` 在技能插件上的行为：重新扫描基础来源、报告没能加载的候选
//! 文件，并让斜杠命令立即与目录对齐。

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{DispatchMode, EventRouting, PreparedPlugin, Runtime, ServiceVisibility};
use core_runtime_services::server_lifecycle::{
    ReloadPartResult, ReloadRequested, ReloadScope, ReloadType,
};
use skill_command_contracts::{ExtensionScope, SkillCatalogService, SlashCommandRegistryService};
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::runtime::Handle;

const BASE_SCOPES: [ExtensionScope; 4] = [
    ExtensionScope::User,
    ExtensionScope::Local,
    ExtensionScope::Additional,
    ExtensionScope::Project,
];

fn write_skill(root: &Path, name: &str, body: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n---\n{body}\n"),
    )
    .unwrap();
}

fn config(user: &Path, project: &Path) -> SkillConfig {
    SkillConfig {
        user_root: user.to_owned(),
        project_root: project.to_owned(),
        additional_root: None,
        state_path: None,
        max_file_bytes: 64 * 1024,
        tool: None,
        commands: None,
    }
}

#[test]
fn rescan_reports_the_skills_found_and_the_candidates_that_could_not_be_loaded() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "shared", "user body");
    write_skill(project.path(), "shared", "project body");
    write_skill(project.path(), "review", "Review the change.");
    // 正文为空，加载时被跳过。
    write_skill(user.path(), "empty", "   ");
    let service =
        SkillCatalogService::new(SkillCatalog::load(&config(user.path(), project.path())).unwrap());

    let scan = service.rescan_at(&BASE_SCOPES, None).unwrap();
    // 同名的技能按裁决只计一次。
    assert_eq!(scan.found, ["review", "shared"]);
    assert_eq!(
        scan.skipped,
        [("empty".to_owned(), "missing_frontmatter".to_owned())]
    );

    // 只统计用户级来源时，项目级的技能不在结果里。
    let scan = service.rescan_at(&[ExtensionScope::User], None).unwrap();
    assert_eq!(scan.found, ["shared"]);
    assert_eq!(scan.skipped.len(), 1);
}

#[test]
fn rescan_uses_the_directory_of_the_request_for_project_skills() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(project.path(), "here", "Here.");
    let elsewhere = TempDir::new().unwrap();
    write_skill(
        &elsewhere.path().join(".cac").join("skills"),
        "there",
        "There.",
    );
    let service =
        SkillCatalogService::new(SkillCatalog::load(&config(user.path(), project.path())).unwrap());

    let scan = service.rescan_at(&BASE_SCOPES, None).unwrap();
    assert_eq!(scan.found, ["here"]);
    let scan = service
        .rescan_at(&BASE_SCOPES, Some(elsewhere.path()))
        .unwrap();
    assert_eq!(scan.found, ["there"]);
}

/// 先挂载注册表，再挂载技能插件。
async fn mount(
    user: &Path,
    project: &Path,
) -> (
    Runtime,
    Arc<SkillCatalogService>,
    Arc<SlashCommandRegistryService>,
) {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(
            PreparedPlugin::prepare(codeagent_plugin_slash_command::SlashCommandPlugin, ())
                .unwrap(),
        )
        .await
        .unwrap();
    context
        .spawn(PreparedPlugin::prepare(SkillPlugin, config(user, project)).unwrap())
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let registry = context
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    (runtime, catalog, registry)
}

/// 像 Bootstrap 一样派发一次重载，返回订阅者的结果。
async fn reload(
    runtime: &Runtime,
    target: ReloadType,
    directory: Option<&Path>,
) -> Vec<ReloadPartResult> {
    runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ReloadRequested>(
            DispatchMode::Parallel,
            ReloadRequested {
                reload_id: "reload-test".to_owned(),
                scope: ReloadScope::All,
                target,
                directory: directory.map(Path::to_path_buf),
                workspace: None,
            },
        )
        .unwrap()
        .collect()
        .await
        .unwrap()
}

fn command_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    // 注册表自带内置的 `/reload` 和 `/statusline`，随程序发布的内置技能也登记为斜杠命令；
    // 这里只关心磁盘上的技能贡献的命令。
    let mut names: Vec<String> = registry
        .list()
        .into_iter()
        .filter(|command| {
            command.name != "reload"
                && command.name != codeagent_plugin_slash_command::STATUSLINE_COMMAND_NAME
        })
        .map(|command| command.name)
        .filter(|name| {
            !codeagent_plugin_skill_management::BUNDLED_SKILL_NAMES.contains(&name.as_str())
        })
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn reload_reports_the_rescan_and_aligns_slash_commands_immediately() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "early", "Edit with care.");
    let (runtime, _catalog, registry) = mount(user.path(), project.path()).await;
    assert_eq!(command_names(&registry), ["early"]);

    // 挂载之后才出现的技能：平时要等下一次轮询才会成为斜杠命令。
    write_skill(user.path(), "late", "Run late.");
    write_skill(project.path(), "empty", "");

    let results = reload(&runtime, ReloadType::Skills, None).await;
    assert_eq!(results.len(), 1, "exactly one participant answers skills");
    let result = &results[0];
    assert_eq!(result.success, 2, "{result:?}");
    assert_eq!(result.failed, 1, "{result:?}");
    assert_eq!(
        result.errors,
        ["empty could not be loaded: missing_frontmatter"]
    );

    // 重载返回时注册表已经对齐，不需要等轮询周期。
    assert_eq!(command_names(&registry), ["early", "late"]);
}

#[tokio::test]
async fn the_listener_only_answers_the_skills_type() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let (runtime, _catalog, _registry) = mount(user.path(), project.path()).await;
    for target in [
        ReloadType::Commands,
        ReloadType::Agents,
        ReloadType::Extensions,
        ReloadType::Mcp,
        ReloadType::Plugins,
    ] {
        assert!(
            reload(&runtime, target, None).await.is_empty(),
            "{target:?} is not answered by the skill plugin"
        );
    }
}
