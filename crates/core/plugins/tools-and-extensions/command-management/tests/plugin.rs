//! 文件型命令的生命周期、列表/详情和加载行为，以及贡献的
//! `/<commandname>` 斜杠命令及其热加载。

use codeagent_plugin_command_management::{
    CommandCatalog, CommandConfig, CommandPlugin, CommandSlashSync,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};

use core_contracts::CancellationToken;
use skill_command_contracts::{CommandCatalogService, SlashCommandRegistryService};
use skill_command_contracts::{
    CommandDefinition, CommandProvider, CommandSummary, ExtensionError, ExtensionScope,
    SlashCommandContext, SlashCommandError, SlashCommandResult,
};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::runtime::Handle;

fn write_command(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!("---\ndescription: command description\n---\n{body}\n"),
    )
    .unwrap();
}

fn slash_context() -> SlashCommandContext<'static> {
    SlashCommandContext {
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

fn sorted_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    let mut names: Vec<_> = registry.list().into_iter().map(|c| c.name).collect();
    names.sort();
    names
}

#[tokio::test]
async fn command_catalog_lists_details_and_loads_namespaced_commands() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "review.md", "Review the change.");
    write_command(project.path(), "team/fix.md", "Fix the issue.");
    fs::write(project.path().join("broken.md"), "no frontmatter").unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                CommandPlugin,
                CommandConfig::new(user.path(), project.path()),
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let catalog = context
        .reflect()
        .get::<CommandCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let names: Vec<_> = catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(names, ["review", "team:fix"]);

    let detail = catalog.get("team:fix").unwrap();
    assert_eq!(detail.summary.description, "command description");
    assert_eq!(detail.content.trim(), "Fix the issue.");
    assert_eq!(catalog.load("team:fix").unwrap().trim(), "Fix the issue.");

    fiber.dispose().await.unwrap();
    assert!(
        context
            .reflect()
            .get::<CommandCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );
}

struct StaticCommandProvider;

impl CommandProvider for StaticCommandProvider {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        Ok(vec![CommandSummary {
            name: "virtual".into(),
            description: "from another provider".into(),
            scope: ExtensionScope::User,
            path: "virtual".into(),
        }])
    }

    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        if name != "virtual" {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(CommandDefinition {
            summary: self.list()?.remove(0),
            content: "Virtual body".into(),
        })
    }
}

#[test]
fn registry_accepts_and_removes_an_external_provider() {
    let service = CommandCatalogService::new(CommandCatalog::new());
    let registration = service.register_provider(Arc::new(StaticCommandProvider));
    assert_eq!(service.list().unwrap()[0].name, "virtual");
    assert_eq!(service.load("virtual").unwrap(), "Virtual body");
    drop(registration);
    assert!(matches!(
        service.get("virtual"),
        Err(ExtensionError::NotFound(_))
    ));
}

#[tokio::test]
async fn project_command_shadows_a_user_command_with_the_same_name() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "shared.md", "user body");
    write_command(project.path(), "shared.md", "project body");

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                CommandPlugin,
                CommandConfig::new(user.path(), project.path()),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<CommandCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(catalog.load("shared").unwrap().contains("project body"));
    assert_eq!(
        catalog.get("shared").unwrap().summary.scope,
        ExtensionScope::Project
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn command_plugin_without_the_slash_registry_still_works() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "review.md", "Review the change.");
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(
                CommandPlugin,
                CommandConfig::new(user.path(), project.path()),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        context
            .reflect()
            .get::<CommandCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .is_some()
    );
    assert!(
        context
            .reflect()
            .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );
    fiber.dispose().await.unwrap();
}

struct Mounted {
    registry_fiber: cordis_plugin_sdk::FiberHandle,
    command_fiber: cordis_plugin_sdk::FiberHandle,
    registry: Arc<SlashCommandRegistryService>,
}

/// 先挂载注册表，再挂载 command 插件。
async fn mount_with_registry(user: &Path, project: &Path) -> Mounted {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let registry_fiber = context
        .spawn(
            PreparedPlugin::prepare(codeagent_plugin_slash_command::SlashCommandPlugin, ())
                .unwrap(),
        )
        .await
        .unwrap();
    let command_fiber = context
        .spawn(PreparedPlugin::prepare(CommandPlugin, CommandConfig::new(user, project)).unwrap())
        .await
        .unwrap();
    Mounted {
        registry_fiber,
        command_fiber,
        registry: context
            .reflect()
            .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    }
}

#[tokio::test]
async fn each_command_is_registered_as_a_slash_command_with_namespace() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "review.md", "Review the change.");
    write_command(project.path(), "team/fix.md", "Fix the issue.");

    let mounted = mount_with_registry(user.path(), project.path()).await;
    assert_eq!(sorted_names(&mounted.registry), ["review", "team:fix"]);

    // `/team:fix` 解析到带命名空间的资产并提交其正文。
    let result = mounted
        .registry
        .dispatch_line("/team:fix", &slash_context())
        .await
        .unwrap();
    assert_eq!(result, SlashCommandResult::Submit("Fix the issue.".into()));
    let result = mounted
        .registry
        .dispatch_line("/review", &slash_context())
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Submit("Review the change.".into())
    );

    // 未知命令会按原样报告。
    assert!(matches!(
        mounted.registry.dispatch_line("/nope", &slash_context()).await,
        Err(SlashCommandError::Unknown(name)) if name == "nope"
    ));

    mounted.command_fiber.dispose().await.unwrap();
    assert!(mounted.registry.list().is_empty());
    mounted.registry_fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn sync_registers_new_and_unregisters_removed_commands() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "first.md", "First body.");

    let registry = Arc::new(SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    ));
    let catalog = Arc::new(CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap(),
    ));
    let sync = CommandSlashSync::new();

    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first"]);

    // 幂等。
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first"]);

    // 出现新的带命名空间的文件 -> 已注册。
    write_command(project.path(), "team/fix.md", "Fix the issue.");
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first", "team:fix"]);

    // 文件消失 -> 已注销。
    fs::remove_file(user.path().join("first.md")).unwrap();
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["team:fix"]);

    // 因为 Provider 在每次加载时重新扫描，内容修改立即可见。
    write_command(project.path(), "team/fix.md", "Fix the issue v2.");
    let result = registry
        .dispatch_line("/team:fix", &slash_context())
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Submit("Fix the issue v2.".into())
    );

    // 释放同步器会注销它注册的所有命令。
    drop(sync);
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn mounted_plugin_runs_the_sync_task() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_command(user.path(), "review.md", "Review the change.");
    let mounted = mount_with_registry(user.path(), project.path()).await;
    assert_eq!(sorted_names(&mounted.registry), ["review"]);

    // 让轮询任务跑几个周期，确认它不会 panic。
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(sorted_names(&mounted.registry), ["review"]);

    mounted.command_fiber.dispose().await.unwrap();
    assert!(mounted.registry.list().is_empty());
    mounted.registry_fiber.dispose().await.unwrap();
}
