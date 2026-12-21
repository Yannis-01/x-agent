//! 命令目录在真实文件布局上的基础增删查改行为。
//!
//! 只测试 `CommandCatalogService`——其他插件消费的 Cordis 公开
//! 接口。不涉及斜杠注册表，也不涉及 HTTP。命令目录由技能插件提供，下面
//! 挂载带有命令配置的技能插件。

// 这套测试不列出注册表里的名称，共用模块里过滤名称的函数在这里用不到。
#[allow(dead_code)]
#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_skill_management::{CommandCatalog, CommandConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};

use skill_command_contracts::CommandCatalogService;
use skill_command_contracts::{ExtensionError, ExtensionScope};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// `relative` 可以包含子目录：`team/fix.md` 对应 `team:fix`。
fn write(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!("---\ndescription: {relative} command\n---\n{body}\n"),
    )
    .unwrap();
}

struct Fixture {
    _runtime: Arc<Runtime>,
    catalog: Arc<CommandCatalogService>,
    user: TempDir,
    project: TempDir,
}

async fn mount() -> Fixture {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let runtime = Arc::new(Runtime::new(Handle::current()));
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                SkillPlugin,
                support::command_only(user.path(), project.path()),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let catalog = runtime
        .context()
        .reflect()
        .get::<CommandCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    Fixture {
        _runtime: runtime,
        catalog,
        user,
        project,
    }
}

fn names(catalog: &CommandCatalogService) -> Vec<String> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect()
}

// ---- 读取 ----

#[tokio::test]
async fn list_is_empty_when_no_files_exist() {
    let f = mount().await;
    assert!(f.catalog.list().unwrap().is_empty());
}

#[tokio::test]
async fn list_recurses_subdirectories_and_maps_them_to_a_colon_namespace() {
    let f = mount().await;
    write(f.user.path(), "review.md", "Review.");
    write(f.project.path(), "team/fix.md", "Fix.");
    write(f.project.path(), "team/deep/nested.md", "Nested.");

    assert_eq!(
        names(&f.catalog),
        ["review", "team:deep:nested", "team:fix"]
    );
    let commands = f.catalog.list().unwrap();
    let by = |n: &str| commands.iter().find(|c| c.name == n).unwrap();
    assert_eq!(by("review").scope, ExtensionScope::User);
    assert_eq!(by("team:fix").scope, ExtensionScope::Project);
    assert_eq!(by("team:fix").description, "team/fix.md command");
    assert!(
        by("team:fix")
            .path
            .replace('\\', "/")
            .ends_with("team/fix.md")
    );
}

#[tokio::test]
async fn get_returns_metadata_and_load_returns_the_body() {
    let f = mount().await;
    write(f.user.path(), "team/fix.md", "Fix the issue.");

    let command = f.catalog.get("team:fix").unwrap();
    assert_eq!(command.summary.name, "team:fix");
    assert_eq!(command.summary.description, "team/fix.md command");
    assert_eq!(command.content, "Fix the issue.");
    assert_eq!(f.catalog.load("team:fix").unwrap(), "Fix the issue.");
}

#[tokio::test]
async fn get_an_unknown_command_is_not_found() {
    let f = mount().await;
    write(f.user.path(), "present.md", "Body.");
    assert!(matches!(
        f.catalog.get("absent"),
        Err(ExtensionError::NotFound(name)) if name == "absent"
    ));
    assert!(matches!(
        f.catalog.load("absent"),
        Err(ExtensionError::NotFound(_))
    ));
    // 必须使用命名空间形式；路径形式无法解析。
    assert!(matches!(
        f.catalog.get("team/fix"),
        Err(ExtensionError::NotFound(_))
    ));
}

#[tokio::test]
async fn description_falls_back_to_the_first_body_line() {
    let f = mount().await;
    fs::write(
        f.user.path().join("nodesc.md"),
        "---\n---\n# Just do it\n\nbody\n",
    )
    .unwrap();
    assert_eq!(
        f.catalog.get("nodesc").unwrap().summary.description,
        "Just do it"
    );
}

// ---- 非法输入 ----

#[tokio::test]
async fn malformed_files_are_skipped_without_breaking_the_catalogue() {
    let f = mount().await;
    write(f.user.path(), "good.md", "Good.");
    fs::write(f.user.path().join("no-frontmatter.md"), "just text").unwrap();
    fs::write(
        f.user.path().join("bad-yaml.md"),
        "---\ndescription: [\n---\nbody",
    )
    .unwrap();
    fs::write(
        f.user.path().join("empty-body.md"),
        "---\ndescription: x\n---\n\n",
    )
    .unwrap();
    fs::write(f.user.path().join("notes.txt"), "not markdown").unwrap();

    assert_eq!(names(&f.catalog), ["good"]);
}

// ---- 更新 ----

#[tokio::test]
async fn editing_a_file_is_visible_on_the_next_read_without_remount() {
    let f = mount().await;
    write(f.user.path(), "live.md", "v1");
    assert_eq!(f.catalog.load("live").unwrap(), "v1");

    write(f.user.path(), "live.md", "v2");
    assert_eq!(f.catalog.load("live").unwrap(), "v2");
}

// ---- 删除（通过移除文件；SDK 的 DELETE 端点做的是同样的事）----

#[tokio::test]
async fn removing_the_file_removes_the_command_from_list_and_get() {
    let f = mount().await;
    write(f.user.path(), "team/fix.md", "Fix.");
    write(f.user.path(), "keep.md", "Keep.");
    assert_eq!(names(&f.catalog), ["keep", "team:fix"]);

    fs::remove_file(f.user.path().join("team/fix.md")).unwrap();
    assert_eq!(names(&f.catalog), ["keep"]);
    assert!(matches!(
        f.catalog.get("team:fix"),
        Err(ExtensionError::NotFound(_))
    ));
    // 兄弟文件不受影响。
    assert!(f.user.path().join("keep.md").exists());
}

#[tokio::test]
async fn adding_a_file_after_mount_makes_it_visible_immediately() {
    let f = mount().await;
    assert!(names(&f.catalog).is_empty());
    write(f.project.path(), "later/nested.md", "Body.");
    assert_eq!(names(&f.catalog), ["later:nested"]);
}

// ---- 优先级 ----

#[tokio::test]
async fn project_overrides_user_and_removing_the_project_one_falls_back_to_user() {
    let f = mount().await;
    write(f.user.path(), "same.md", "user");
    write(f.project.path(), "same.md", "project");
    assert_eq!(f.catalog.load("same").unwrap(), "project");
    assert_eq!(
        f.catalog.get("same").unwrap().summary.scope,
        ExtensionScope::Project
    );

    fs::remove_file(f.project.path().join("same.md")).unwrap();
    assert_eq!(f.catalog.load("same").unwrap(), "user");
    assert_eq!(
        f.catalog.get("same").unwrap().summary.scope,
        ExtensionScope::User
    );
}

// ---- 直接构造（不经过 Cordis）----

#[tokio::test]
async fn catalog_can_be_constructed_and_queried_without_cordis() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write(user.path(), "a.md", "A.");
    let catalog = CommandCatalogService::new(
        CommandCatalog::load(&CommandConfig::new(user.path(), project.path())).unwrap(),
    );
    assert_eq!(catalog.list().unwrap()[0].name, "a");
}
