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

/// 磁盘上的技能贡献的斜杠命令；随程序发布的内置技能不在这里。
/// 斜杠命令的名单。注册表自带内置的 `/reload` 和 `/statusline`；随程序发布的
/// 内置技能也登记为斜杠命令，这里不计入。
fn sorted_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    let mut names: Vec<_> = registry
        .list()
        .into_iter()
        .map(|c| c.name)
        .filter(|name| name != codeagent_plugin_slash_command::STATUSLINE_COMMAND_NAME)
        .filter(|name| {
            !codeagent_plugin_skill_management::BUNDLED_SKILL_NAMES.contains(&name.as_str())
        })
        .collect();
    names.sort();
    names
}

/// 按插件的做法同步一次：先在阻塞线程池上取目录快照，再对齐注册表。
async fn run_sync(
    sync: &SkillSlashSync,
    registry: &SlashCommandRegistryService,
    catalog: &Arc<SkillCatalogService>,
) {
    let skills = SkillSlashSync::snapshot(catalog.clone())
        .await
        .expect("the catalogue is readable");
    sync.sync(registry, catalog, skills);
}

#[tokio::test]
async fn sync_registers_new_and_unregisters_removed_skills() {
    isolate_usage_dir();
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

    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(sorted_names(&registry), ["first"]);

    // 幂等：没有变化时再次同步不会注册任何新内容。
    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(sorted_names(&registry), ["first"]);

    // 出现新文件 -> 下一次同步时注册。
    write_skill(user.path(), "second", "Second body.");
    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(sorted_names(&registry), ["first", "second"]);

    // 文件消失 -> 下一次同步时注销。
    fs::remove_dir_all(user.path().join("first")).unwrap();
    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(sorted_names(&registry), ["second"]);

    // 因为 Provider 在每次加载时重新扫描，内容修改立即可见。
    write_skill(user.path(), "second", "Second body v2.");
    let result = registry
        .dispatch_line(
            "/second",
            &SlashCommandContext {
                directory: None,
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
    isolate_usage_dir();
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
    // 注册表自带内置的 `/reload`；技能贡献的是 `first`。
    assert_eq!(sorted_names(&registry), ["first", "reload"]);

    // 让轮询任务跑几个周期，确认它不会 panic。
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(sorted_names(&registry), ["first", "reload"]);

    skill_fiber.dispose().await.unwrap();
    // 技能贡献的命令随插件一起消失，只剩内置的命令。
    assert_eq!(sorted_names(&registry), ["reload"]);
    registry_fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn a_disabled_skill_is_not_a_slash_command_until_it_is_enabled_again() {
    isolate_usage_dir();
    // A disabled skill must not stay advertised as an invocable slash command:
    // the registry listing is what clients show as callable, while the
    // execution path refuses to load a disabled skill.
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(user.path(), "first", "First body.");
    write_skill(user.path(), "second", "Second body.");

    let registry = Arc::new(SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    ));
    let catalog = Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    ));
    let sync = SkillSlashSync::new();

    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(sorted_names(&registry), ["first", "second"]);

    catalog.set_enabled("first", false).unwrap();
    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(
        sorted_names(&registry),
        ["second"],
        "a disabled skill is unregistered"
    );

    // Re-enabling brings the command back with its current description.
    catalog.set_enabled("first", true).unwrap();
    run_sync(&sync, &registry, &catalog).await;
    assert_eq!(sorted_names(&registry), ["first", "second"]);
    let listed = registry.list();
    let first = listed.iter().find(|c| c.name == "first").unwrap();
    assert_eq!(first.description, "first description");
}

#[tokio::test]
async fn one_sync_reads_the_catalogue_once_regardless_of_how_many_skills_exist() {
    isolate_usage_dir();
    // A file-backed provider rescans and re-parses its whole root on every
    // `get()`. The synchroniser must take one `list()` snapshot and use the
    // descriptions it already carries instead of calling `get()` per name,
    // otherwise each sync reads the directory a number of times that grows
    // with the square of the skill count.
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    for index in 0_i32..12_i32 {
        write_skill(user.path(), &format!("skill-{index:02}"), "Body.");
    }

    // Count root scans by wrapping the file provider in a counting provider.
    struct Counting {
        inner: Arc<codeagent_plugin_skill_management::FileSystemSkillProvider>,
        reads: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl skill_command_contracts::SkillProvider for Counting {
        fn list(
            &self,
        ) -> Result<
            Vec<skill_command_contracts::SkillSummary>,
            skill_command_contracts::ExtensionError,
        > {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.list()
        }
        fn get(
            &self,
            name: &str,
        ) -> Result<skill_command_contracts::SkillDefinition, skill_command_contracts::ExtensionError>
        {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.get(name)
        }
        fn scope(&self) -> skill_command_contracts::ExtensionScope {
            self.inner.scope()
        }
        fn priority(&self) -> u32 {
            self.inner.priority()
        }
    }

    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::new(SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    ));
    let _handle = counted.register_provider(Arc::new(Counting {
        inner: Arc::new(
            codeagent_plugin_skill_management::FileSystemSkillProvider::user(user.path()),
        ),
        reads: Arc::clone(&reads),
    }));
    let registry = Arc::new(SlashCommandRegistryService::new(
        codeagent_plugin_slash_command::SlashCommandRegistry::new(),
    ));
    let sync = SkillSlashSync::new();

    run_sync(&sync, &registry, &counted).await;
    assert_eq!(sorted_names(&registry).len(), 12);
    assert_eq!(
        reads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one sync must read the catalogue exactly once"
    );

    // A second sync with no change is also a single read.
    run_sync(&sync, &registry, &counted).await;
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
}
