//! 带 `paths` 的条件技能：在被读写的文件匹配之前不能使用，匹配之后永久可用。

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::CancellationToken;
use skill_command_contracts::{
    Caller, ExtensionError, SkillCatalogService, SlashCommandContext, SlashCommandRegistryService,
    SlashCommandResult,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::runtime::Handle;

/// 技能使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时目录。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

fn write_skill(root: &Path, name: &str, paths: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {name} description\n{paths}---\nUse {name} with care.\n"
        ),
    )
    .unwrap();
}

/// 四个技能：一个没有路径条件，三个有。
fn skills() -> TempDir {
    let user = TempDir::new().unwrap();
    write_skill(user.path(), "always", "");
    write_skill(user.path(), "rust-guide", "paths:\n  - src/**/*.rs\n");
    write_skill(user.path(), "docs-guide", "paths:\n  - docs/\n");
    write_skill(user.path(), "lib-guide", "paths:\n  - src/lib.rs\n");
    user
}

fn names(skills: &[skill_command_contracts::SkillSummary]) -> Vec<String> {
    let mut names: Vec<String> = skills.iter().map(|skill| skill.name.clone()).collect();
    names.sort();
    names
}

fn not_available(error: ExtensionError, skill: &str) -> bool {
    matches!(error, ExtensionError::NotInvocable(name, reason) if name == skill && reason.contains("matching file"))
}

#[test]
fn a_conditional_skill_waits_for_a_matching_file() {
    isolate_usage_dir();
    let user = skills();
    let project = TempDir::new().unwrap();
    let catalog = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    );

    // The managing list shows every skill; the list in use leaves the conditional
    // ones out.
    assert_eq!(
        names(&catalog.list().unwrap()),
        ["always", "docs-guide", "lib-guide", "rust-guide"]
    );
    assert_eq!(names(&catalog.list_available().unwrap()), ["always"]);
    assert!(not_available(
        catalog
            .load_for("rust-guide", Caller::User, None)
            .unwrap_err(),
        "rust-guide"
    ));
    assert!(not_available(
        catalog
            .load_for("rust-guide", Caller::Model, None)
            .unwrap_err(),
        "rust-guide"
    ));
    // A skill without paths is available as usual.
    assert_eq!(
        catalog
            .load_for("always", Caller::User, None)
            .unwrap()
            .content,
        "Use always with care."
    );

    // A file that matches nothing activates nothing.
    let elsewhere = project.path().join("notes.txt");
    assert_eq!(
        catalog
            .activate_for_paths(&[elsewhere], Some(project.path()))
            .unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(names(&catalog.list_available().unwrap()), ["always"]);

    // Absolute and relative paths both match, each against the base directory.
    let source = project.path().join("src").join("main.rs");
    assert_eq!(
        catalog
            .activate_for_paths(std::slice::from_ref(&source), Some(project.path()))
            .unwrap(),
        ["rust-guide"]
    );
    assert_eq!(
        catalog
            .activate_for_paths(&[PathBuf::from("src/lib.rs")], Some(project.path()))
            .unwrap(),
        // `rust-guide` was activated by the previous call, so only the skill that
        // matches this file alone is new.
        ["lib-guide"]
    );
    // A pattern written for a directory matches the files below it.
    let guide = project.path().join("docs").join("intro.md");
    assert_eq!(
        catalog
            .activate_for_paths(&[guide], Some(project.path()))
            .unwrap(),
        ["docs-guide"]
    );
    assert_eq!(
        names(&catalog.list_available().unwrap()),
        ["always", "docs-guide", "lib-guide", "rust-guide"]
    );
    assert_eq!(
        catalog
            .load_for("rust-guide", Caller::Model, None)
            .unwrap()
            .content,
        "Use rust-guide with care."
    );
    // Nothing is activated twice.
    assert_eq!(
        catalog
            .activate_for_paths(&[source], Some(project.path()))
            .unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_file_outside_the_base_directory_is_matched_as_written() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    write_skill(user.path(), "config-guide", "paths:\n  - config/*.toml\n");
    let project = TempDir::new().unwrap();
    let catalog = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    );
    let other = TempDir::new().unwrap();
    // The file is not below the base directory, so it is matched by its own shape.
    assert_eq!(
        catalog
            .activate_for_paths(
                &[other.path().join("config").join("app.toml")],
                Some(project.path())
            )
            .unwrap(),
        Vec::<String>::new()
    );
    // The same pattern written for the file that is below the base directory.
    assert_eq!(
        catalog
            .activate_for_paths(
                &[project.path().join("config").join("app.toml")],
                Some(project.path())
            )
            .unwrap(),
        ["config-guide"]
    );
}

#[test]
fn activation_belongs_to_one_catalogue() {
    isolate_usage_dir();
    let user = skills();
    let project = TempDir::new().unwrap();
    let config = SkillConfig::new(user.path(), project.path());
    let first = SkillCatalogService::new(SkillCatalog::load(&config).unwrap());
    let file = project.path().join("src").join("main.rs");
    assert_eq!(
        first
            .activate_for_paths(std::slice::from_ref(&file), Some(project.path()))
            .unwrap(),
        ["rust-guide"]
    );
    // A reload keeps the activation: the skill is still in use afterwards.
    first.rescan_at(&[], None).unwrap();
    assert!(names(&first.list_available().unwrap()).contains(&"rust-guide".to_owned()));
    // A new catalogue starts over: activation is kept in memory only.
    let second = SkillCatalogService::new(SkillCatalog::load(&config).unwrap());
    assert_eq!(names(&second.list_available().unwrap()), ["always"]);
}

#[test]
fn a_skill_whose_paths_are_not_valid_is_unconditional() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    // The field is ignored when one of its patterns cannot be read.
    write_skill(user.path(), "broken", "paths:\n  - 'src/[a'\n");
    let project = TempDir::new().unwrap();
    let catalog = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    );
    assert_eq!(names(&catalog.list_available().unwrap()), ["broken"]);
}

/// 斜杠命令的名单。注册表自带内置的 `/reload`，随程序发布的内置技能也登记为
/// 斜杠命令；这里只关心磁盘上的技能贡献的命令。
fn slash_names(registry: &SlashCommandRegistryService) -> Vec<String> {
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

/// 等到 `expected` 里的命令都登记之后，返回当前的名单。
async fn wait_for_names(
    registry: &Arc<SlashCommandRegistryService>,
    expected: &[&str],
) -> Vec<String> {
    let mut listed = slash_names(registry);
    for _ in 0..200 {
        if expected
            .iter()
            .all(|name| listed.iter().any(|listed| listed == name))
        {
            return listed;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        listed = slash_names(registry);
    }
    listed
}

#[tokio::test]
async fn an_activated_skill_becomes_a_slash_command() {
    isolate_usage_dir();
    let user = skills();
    let project = TempDir::new().unwrap();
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
        .spawn(
            PreparedPlugin::prepare(SkillPlugin, SkillConfig::new(user.path(), project.path()))
                .unwrap(),
        )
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
    wait_for_names(&registry, &["always"]).await;

    let slash = SlashCommandContext {
        directory: None,
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    };
    // Until the skill is activated, `/rust-guide` is not a command of this plugin.
    assert!(registry.dispatch_line("/rust-guide", &slash).await.is_err());

    let file = project.path().join("src").join("main.rs");
    catalog
        .activate_for_paths(&[file], Some(project.path()))
        .unwrap();
    wait_for_names(&registry, &["always", "rust-guide"]).await;
    let result = registry.dispatch_line("/rust-guide", &slash).await.unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Submit("Use rust-guide with care.".to_owned())
    );
    drop(runtime);
}
