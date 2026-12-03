//! `SkillSlashSync` reconciles the slash registry with the catalogue:
//! registers new skills, unregisters removed ones, and is idempotent.

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin, SkillSlashSync};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::CancellationToken;
use skill_command_contracts::{SkillCatalogService, SlashCommandRegistryService};
use skill_command_contracts::{SlashCommandContext, SlashCommandResult};
use std::{fs, path::Path, sync::Arc, time::Duration};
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

fn sorted_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    let mut names: Vec<_> = registry.list().into_iter().map(|c| c.name).collect();
    names.sort();
    names
}

#[tokio::test]
async fn sync_registers_new_and_unregisters_removed_skills() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "first", "First body.");

    let registry = Arc::new(SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    ));
    let catalog = Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    ));
    let sync = SkillSlashSync::new();

    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first"]);

    // Idempotent: a second sync without changes registers nothing new.
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first"]);

    // A new file appears -> registered on the next sync.
    write_skill(user.path(), "second", "Second body.");
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first", "second"]);

    // A file disappears -> unregistered on the next sync.
    fs::remove_dir_all(user.path().join("first")).unwrap();
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["second"]);

    // Content edits are visible because the provider rescans on each load.
    write_skill(user.path(), "second", "Second body v2.");
    let result = registry
        .dispatch_line(
            "/second",
            &SlashCommandContext {
                session_id: None,
                cancellation: CancellationToken::default(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result, SlashCommandResult::Submit("Second body v2.".into()));

    // Dropping the synchroniser unregisters everything it registered.
    drop(sync);
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn mounted_plugin_runs_the_sync_task() {
    // The plugin starts a poll task; with real time the first sync already
    // happened in `apply`, so the command is there before the first tick.
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "first", "First body.");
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
            PreparedPlugin::prepare(SkillPlugin, SkillConfig::new(user.path(), project.path()))
                .unwrap(),
        )
        .await
        .unwrap();
    let registry = context
        .lookup_service::<SlashCommandRegistryService>()
        .unwrap();
    assert_eq!(sorted_names(&registry), ["first"]);

    // Let the poll task run a couple of ticks so we know it does not panic.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(sorted_names(&registry), ["first"]);

    skill_fiber.dispose().await.unwrap();
    assert!(registry.list().is_empty());
    registry_fiber.dispose().await.unwrap();
}
