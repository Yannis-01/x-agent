//! `SkillSlashSync` 让斜杠注册表与目录对齐：
//! 注册新技能、注销被删除的技能，并且幂等。

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin, SkillSlashSync};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};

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

    // 幂等：没有变化时再次同步不会注册任何新内容。
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first"]);

    // 出现新文件 -> 下一次同步时注册。
    write_skill(user.path(), "second", "Second body.");
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["first", "second"]);

    // 文件消失 -> 下一次同步时注销。
    fs::remove_dir_all(user.path().join("first")).unwrap();
    sync.sync(&registry, &catalog);
    assert_eq!(sorted_names(&registry), ["second"]);

    // 因为 Provider 在每次加载时重新扫描，内容修改立即可见。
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

    // 释放同步器会注销它注册的所有内容。
    drop(sync);
    assert!(registry.list().is_empty());
}

#[tokio::test]
async fn mounted_plugin_runs_the_sync_task() {
    // 插件启动了轮询任务；在真实时间下，首次同步已经在
    // `apply` 中完成，因此命令在第一个周期之前就已存在。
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
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert_eq!(sorted_names(&registry), ["first"]);

    // 让轮询任务跑几个周期，确认它不会 panic。
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(sorted_names(&registry), ["first"]);

    skill_fiber.dispose().await.unwrap();
    assert!(registry.list().is_empty());
    registry_fiber.dispose().await.unwrap();
}
