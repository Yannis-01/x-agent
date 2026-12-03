//! Lifecycle, list/detail, enable/disable and load behaviour, plus the
//! contributed `/<skillname>` slash commands and their hot reload.

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::CancellationToken;
use skill_command_contracts::{
    ExtensionError, ExtensionScope, SkillDefinition, SkillProvider, SkillSummary,
    SlashCommandContext, SlashCommandError, SlashCommandResult,
};
use skill_command_contracts::{SkillCatalogService, SlashCommandRegistryService};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;
use tokio::runtime::Handle;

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
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

fn skill_config(user: &Path, project: &Path, state: Option<&Path>) -> SkillConfig {
    SkillConfig {
        user_root: user.to_owned(),
        project_root: project.to_owned(),
        state_path: state.map(|dir| dir.join("skills.json")),
        max_file_bytes: 64 * 1024,
    }
}

#[tokio::test]
async fn skill_catalog_lists_loads_and_persists_enable_state() {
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

    let catalog = context.lookup_service::<SkillCatalogService>().unwrap();
    let names: Vec<_> = catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    assert_eq!(names, ["review", "safe-edit"]);

    assert_eq!(catalog.load("safe-edit").unwrap().trim(), "Edit with care.");
    let detail = catalog.get("safe-edit").unwrap();
    assert_eq!(detail.summary.description, "safe-edit description");
    assert_eq!(detail.content.trim(), "Edit with care.");

    let disabled = catalog.set_enabled("safe-edit", false).unwrap();
    assert!(!disabled.enabled);
    assert!(matches!(
        catalog.load("safe-edit"),
        Err(ExtensionError::Disabled(_))
    ));
    // Detail remains readable while a skill is disabled.
    assert_eq!(
        catalog.get("safe-edit").unwrap().content.trim(),
        "Edit with care."
    );

    fiber.dispose().await.unwrap();
    assert!(context.lookup_service::<SkillCatalogService>().is_err());

    let reloaded = context
        .spawn(PreparedPlugin::prepare(SkillPlugin, config).unwrap())
        .await
        .unwrap();
    let catalog = context.lookup_service::<SkillCatalogService>().unwrap();
    assert!(
        !catalog
            .list()
            .unwrap()
            .iter()
            .find(|skill| skill.name == "safe-edit")
            .unwrap()
            .enabled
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
            enabled: true,
            path: "virtual".into(),
        }])
    }

    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        if name != "virtual" {
            return Err(ExtensionError::NotFound(name.into()));
        }
        Ok(SkillDefinition {
            summary: self.list()?.remove(0),
            content: "Virtual skill body".into(),
        })
    }
}

#[test]
fn registry_accepts_and_removes_an_external_provider() {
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
    let catalog = context.lookup_service::<SkillCatalogService>().unwrap();
    assert!(catalog.load("shared").unwrap().contains("project body"));
    assert_eq!(
        catalog.get("shared").unwrap().summary.scope,
        ExtensionScope::Project
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn skill_plugin_without_the_slash_registry_still_works() {
    // The registry is optional; mounting the skill plugin alone must not
    // block or fail, and no slash command is contributed.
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
    assert!(context.lookup_service::<SkillCatalogService>().is_ok());
    assert!(
        context
            .lookup_service::<SlashCommandRegistryService>()
            .is_err()
    );
    fiber.dispose().await.unwrap();
}

struct Mounted {
    registry_fiber: cordis_plugin_sdk::FiberHandle,
    skill_fiber: cordis_plugin_sdk::FiberHandle,
    registry: Arc<SlashCommandRegistryService>,
    catalog: Arc<SkillCatalogService>,
}

/// Mount the registry first, then the skill plugin.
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
            .lookup_service::<SlashCommandRegistryService>()
            .unwrap(),
        catalog: context.lookup_service::<SkillCatalogService>().unwrap(),
    }
}

fn sorted_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    let mut names: Vec<_> = registry.list().into_iter().map(|c| c.name).collect();
    names.sort();
    names
}

#[tokio::test]
async fn each_skill_is_registered_as_a_slash_command_that_submits_its_body() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    write_skill(user.path(), "safe-edit", "Edit with care.");
    write_skill(project.path(), "review", "Review the change.");

    let mounted = mount_with_registry(user.path(), project.path(), state.path()).await;
    assert_eq!(sorted_names(&mounted.registry), ["review", "safe-edit"]);

    // /safe-edit submits the skill body as a user turn.
    let result = mounted
        .registry
        .dispatch_line("/safe-edit", &slash_context())
        .await
        .unwrap();
    assert_eq!(result, SlashCommandResult::Submit("Edit with care.".into()));

    // A disabled skill can no longer be invoked through its command.
    mounted.catalog.set_enabled("review", false).unwrap();
    assert!(matches!(
        mounted.registry.dispatch_line("/review", &slash_context()).await,
        Err(SlashCommandError::Failed(name, _)) if name == "review"
    ));

    // Disposing the skill plugin unregisters every skill command.
    mounted.skill_fiber.dispose().await.unwrap();
    assert!(mounted.registry.list().is_empty());
    mounted.registry_fiber.dispose().await.unwrap();
}
