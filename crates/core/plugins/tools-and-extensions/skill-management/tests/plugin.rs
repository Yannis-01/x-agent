//! 生命周期、列表/详情、启用/禁用和加载行为，以及贡献的
//! `/<skillname>` 斜杠命令及其热加载。

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};

use core_contracts::CancellationToken;
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillFields, SkillProvider, SkillState,
    SkillSummary, SlashCommandContext, SlashCommandError, SlashCommandResult,
};
use skill_command_contracts::{SkillCatalogService, SlashCommandRegistryService};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// 技能使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时
/// 目录，不改动真实的文件。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

fn write_skill(root: &Path, name: &str, body: &str) {
    let directory = root.join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n---\n{body}\n"),
    )
    .unwrap();
}

fn slash_context() -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

fn skill_config(user: &Path, project: &Path, state: Option<&Path>) -> SkillConfig {
    SkillConfig {
        user_root: user.to_owned(),
        project_root: project.to_owned(),
        additional_root: None,
        state_path: state.map(|dir| dir.join("skills.json")),
        max_file_bytes: 64 * 1024,
        tool: None,
        commands: None,
    }
}

#[test]
fn data_directory_owns_the_user_skill_root() {
    let data_dir = Path::new("/custom/config");
    let config = SkillConfig::for_data_dir(data_dir);
    assert_eq!(config.user_root, data_dir.join("skills"));
}

#[tokio::test]
async fn skill_catalog_lists_loads_and_persists_enable_state() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    write_skill(user.path(), "safe-edit", "Edit with care.");
    write_skill(project.path(), "review", "Review the change.");
    fs::write(project.path().join("broken.md"), "no frontmatter here").unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let config = skill_config(user.path(), project.path(), Some(state.path()));
    let fiber = context
        .spawn(PreparedPlugin::prepare(SkillPlugin, config.clone()).unwrap())
        .await
        .unwrap();

    let catalog = context
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    // 随程序发布的内置技能也在清单里，这里只比较磁盘上的技能。
    let names: Vec<_> = catalog
        .list()
        .unwrap()
        .into_iter()
        .filter(|skill| skill.scope != skill_command_contracts::ExtensionScope::Builtin)
        .map(|skill| skill.name)
        .collect();
    assert_eq!(names, ["review", "safe-edit"]);

    assert_eq!(catalog.load("safe-edit").unwrap().trim(), "Edit with care.");
    let detail = catalog.get("safe-edit").unwrap();
    assert_eq!(detail.summary.description, "safe-edit description");
    assert_eq!(detail.content.trim(), "Edit with care.");

    let disabled = catalog.set_enabled("safe-edit", false).unwrap();
    assert!(!disabled.enabled());
    assert!(matches!(
        catalog.load("safe-edit"),
        Err(ExtensionError::Disabled(_))
    ));
    // 技能被禁用时详情仍然可读。
    assert_eq!(
        catalog.get("safe-edit").unwrap().content.trim(),
        "Edit with care."
    );

    fiber.dispose().await.unwrap();
    assert!(
        context
            .reflect()
            .get::<SkillCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .is_none()
    );

    let reloaded = context
        .spawn(PreparedPlugin::prepare(SkillPlugin, config).unwrap())
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(
        !catalog
            .list()
            .unwrap()
            .iter()
            .find(|skill| skill.name == "safe-edit")
            .unwrap()
            .enabled()
    );
    reloaded.dispose().await.unwrap();
}

struct StaticSkillProvider;

impl SkillProvider for StaticSkillProvider {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        Ok(vec![SkillSummary {
            name: "virtual".into(),
            description: "from another provider".into(),
            when_to_use: None,
            version: None,
            scope: ExtensionScope::User,
            state: SkillState::On,
            path: "virtual".into(),
            is_bundle: false,
            fields: SkillFields::default(),
        }])
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        if name != "virtual" {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(SkillDefinition {
            summary: self.list()?.remove(0),
            content: "Virtual skill body".into(),
            directory: Default::default(),
        })
    }
}

#[test]
fn registry_accepts_and_removes_an_external_provider() {
    isolate_usage_dir();
    let service = SkillCatalogService::new(SkillCatalog::new(None));
    let registration = service.register_provider(Arc::new(StaticSkillProvider));
    assert_eq!(service.list().unwrap()[0].name, "virtual");
    assert_eq!(service.load("virtual").unwrap(), "Virtual skill body");
    drop(registration);
    assert!(matches!(
        service.get("virtual"),
        Err(ExtensionError::NotFound(_))
    ));
}

#[tokio::test]
async fn project_skill_shadows_a_user_skill_with_the_same_name() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "shared", "user body");
    write_skill(project.path(), "shared", "project body");

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let config = SkillConfig::new(user.path(), project.path());
    let fiber = context
        .spawn(PreparedPlugin::prepare(SkillPlugin, config).unwrap())
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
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
async fn skill_plugin_without_the_slash_registry_still_works() {
    isolate_usage_dir();
    // 注册表是可选的；只挂载 skill 插件不能
    // 被阻塞或失败，也不会贡献任何斜杠命令。
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "safe-edit", "Edit with care.");
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(
            PreparedPlugin::prepare(SkillPlugin, skill_config(user.path(), project.path(), None))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        context
            .reflect()
            .get::<SkillCatalogService>(ServiceVisibility::Published)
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
    skill_fiber: cordis_plugin_sdk::FiberHandle,
    registry: Arc<SlashCommandRegistryService>,
    catalog: Arc<SkillCatalogService>,
}

/// 先挂载注册表，再挂载 skill 插件。
async fn mount_with_registry(user: &Path, project: &Path, state: &Path) -> Mounted {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let registry_fiber = context
        .spawn(
            PreparedPlugin::prepare(codeagent_plugin_slash_command::SlashCommandPlugin, ())
                .unwrap(),
        )
        .await
        .unwrap();
    let skill_fiber = context
        .spawn(
            PreparedPlugin::prepare(SkillPlugin, skill_config(user, project, Some(state))).unwrap(),
        )
        .await
        .unwrap();
    Mounted {
        registry_fiber,
        skill_fiber,
        registry: context
            .reflect()
            .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
        catalog: context
            .reflect()
            .get::<SkillCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap(),
    }
}

fn sorted_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    // 注册表自带内置的 `/reload` 和 `/statusline`，随程序发布的内置技能也登记为斜杠命令；
    // 这里只关心磁盘上的技能贡献的命令。
    let mut names: Vec<_> = registry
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
async fn each_skill_is_registered_as_a_slash_command_that_submits_its_body() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    write_skill(user.path(), "safe-edit", "Edit with care.");
    write_skill(project.path(), "review", "Review the change.");

    let mounted = mount_with_registry(user.path(), project.path(), state.path()).await;
    assert_eq!(sorted_names(&mounted.registry), ["review", "safe-edit"]);

    // `/safe-edit` 将技能正文作为用户 Turn 提交。
    let result = mounted
        .registry
        .dispatch_line("/safe-edit", &slash_context())
        .await
        .unwrap();
    assert_eq!(result, SlashCommandResult::Submit("Edit with care.".into()));

    // 被禁用的技能不能再通过其命令调用：在下一次同步注销它的命令之前，
    // 处理函数本身也会拒绝。
    mounted.catalog.set_enabled("review", false).unwrap();
    assert!(matches!(
        mounted.registry.dispatch_line("/review", &slash_context()).await,
        Err(SlashCommandError::NotInvocable(name)) if name == "review"
    ));

    // 释放 skill 插件会注销所有技能命令，注册表里只剩内置的 `/reload` 和 `/statusline`。
    mounted.skill_fiber.dispose().await.unwrap();
    assert!(sorted_names(&mounted.registry).is_empty());
    assert_eq!(
        mounted
            .registry
            .list()
            .iter()
            .map(|command| command.name.as_str())
            .collect::<Vec<_>>(),
        [
            "reload",
            codeagent_plugin_slash_command::STATUSLINE_COMMAND_NAME,
        ]
    );
    mounted.registry_fiber.dispose().await.unwrap();
}
