//! 技能目录在真实文件布局上的基础增删查改行为。
//!
//! 只测试 `SkillCatalogService`——其他插件消费的 Cordis 公开
//! 接口。不涉及斜杠注册表，也不涉及 HTTP。文件在临时目录中
//! 构建，目录的使用方式与插件作者的实际用法一致。

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};

use skill_command_contracts::SkillCatalogService;
use skill_command_contracts::{ExtensionError, ExtensionScope};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// 目录 bundle 形式：`<root>/<name>/SKILL.md`。
fn write_bundle(root: &Path, name: &str, body: &str, extra: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n{extra}---\n{body}\n"),
    )
    .unwrap();
}

/// 单文件形式：`<root>/<name>.md`。
fn write_flat(root: &Path, name: &str, body: &str) {
    fs::write(
        root.join(format!("{name}.md")),
        format!("---\nname: {name}\ndescription: flat {name}\n---\n{body}\n"),
    )
    .unwrap();
}

struct Fixture {
    _runtime: Arc<Runtime>,
    catalog: Arc<SkillCatalogService>,
    user: TempDir,
    project: TempDir,
    state: TempDir,
}

async fn mount() -> Fixture {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let runtime = Arc::new(Runtime::new(Handle::current()));
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                SkillPlugin,
                SkillConfig {
                    user_root: user.path().to_owned(),
                    project_root: project.path().to_owned(),
                    additional_root: None,
                    state_path: Some(state.path().join("skills.json")),
                    max_file_bytes: 64 * 1024,
                    tool: None,
                    commands: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let catalog = runtime
        .context()
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    Fixture {
        _runtime: runtime,
        catalog,
        user,
        project,
        state,
    }
}

/// 磁盘上的技能的名称；随程序发布的内置技能不在这里。
fn names(catalog: &SkillCatalogService) -> Vec<String> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .filter(|skill| skill.scope != skill_command_contracts::ExtensionScope::Builtin)
        .map(|s| s.name)
        .collect()
}

// ---- 读取 ----

#[tokio::test]
async fn list_is_empty_when_no_files_exist() {
    let f = mount().await;
    // 磁盘上没有技能文件时，清单里只有随程序发布的内置技能。
    assert!(names(&f.catalog).is_empty());
    assert_eq!(
        f.catalog
            .list()
            .unwrap()
            .iter()
            .filter(|skill| skill.scope == ExtensionScope::Builtin)
            .count(),
        codeagent_plugin_skill_management::BUNDLED_SKILL_NAMES.len()
    );
}

#[tokio::test]
async fn skills_without_a_name_field_default_to_their_own_file_or_directory_name() {
    // Authors may omit `name`. A bundle takes its directory's name and a flat
    // file takes its own file stem. Flat files must not fall back to the root
    // directory's name, or every nameless flat file in the same root would be
    // called `skills` and collapse into one entry.
    let f = mount().await;
    let write = |path: std::path::PathBuf, body: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("---\ndescription: d\n---\n{body}")).unwrap();
    };
    write(f.user.path().join("alpha.md"), "Alpha.");
    write(f.user.path().join("beta.md"), "Beta.");
    write(f.user.path().join("gamma/SKILL.md"), "Gamma.");

    let listed = names(&f.catalog);
    assert_eq!(
        listed,
        ["alpha", "beta", "gamma"],
        "each nameless skill keeps its own identity"
    );
    assert_eq!(f.catalog.load("alpha").unwrap(), "Alpha.");
    assert_eq!(f.catalog.load("beta").unwrap(), "Beta.");
    assert_eq!(f.catalog.load("gamma").unwrap(), "Gamma.");
}

#[tokio::test]
async fn list_finds_bundles_and_flat_files_in_both_roots_sorted_by_name() {
    let f = mount().await;
    write_bundle(f.user.path(), "safe-edit", "Edit.", "");
    write_flat(f.user.path(), "quick-note", "Note.");
    write_bundle(f.project.path(), "review", "Review.", "");

    assert_eq!(names(&f.catalog), ["quick-note", "review", "safe-edit"]);

    let skills = f.catalog.list().unwrap();
    let by = |n: &str| skills.iter().find(|s| s.name == n).unwrap();
    assert_eq!(by("quick-note").scope, ExtensionScope::User);
    assert_eq!(by("review").scope, ExtensionScope::Project);
    assert_eq!(by("safe-edit").description, "safe-edit description");
    assert_eq!(by("quick-note").description, "flat quick-note");
    assert!(by("safe-edit").path.ends_with("safe-edit/SKILL.md"));
    assert!(by("quick-note").path.ends_with("quick-note.md"));
    assert!(by("safe-edit").enabled());
}

#[tokio::test]
async fn get_returns_metadata_and_the_full_body() {
    let f = mount().await;
    write_bundle(
        f.user.path(),
        "rich",
        "Line one.\nLine two.",
        "when_to_use: for rich work\nversion: 3\n",
    );

    let skill = f.catalog.get("rich").unwrap();
    assert_eq!(skill.summary.name, "rich");
    assert_eq!(skill.summary.when_to_use.as_deref(), Some("for rich work"));
    assert_eq!(skill.summary.version.as_deref(), Some("3"));
    assert_eq!(skill.content, "Line one.\nLine two.");
    assert_eq!(f.catalog.load("rich").unwrap(), "Line one.\nLine two.");
}

#[tokio::test]
async fn get_an_unknown_skill_is_not_found() {
    let f = mount().await;
    write_bundle(f.user.path(), "present", "Body.", "");
    assert!(matches!(
        f.catalog.get("absent"),
        Err(ExtensionError::NotFound(name)) if name == "absent"
    ));
    assert!(matches!(
        f.catalog.load("absent"),
        Err(ExtensionError::NotFound(_))
    ));
}

#[tokio::test]
async fn description_falls_back_to_the_first_body_line() {
    let f = mount().await;
    fs::create_dir_all(f.user.path().join("nodesc")).unwrap();
    fs::write(
        f.user.path().join("nodesc/SKILL.md"),
        "---\nname: nodesc\n---\n# A heading\n\nbody\n",
    )
    .unwrap();
    assert_eq!(
        f.catalog.get("nodesc").unwrap().summary.description,
        "A heading"
    );
}

// ---- 非法输入 ----

#[tokio::test]
async fn malformed_files_are_skipped_without_breaking_the_catalogue() {
    let f = mount().await;
    write_bundle(f.user.path(), "good", "Good.", "");
    fs::write(f.user.path().join("no-frontmatter.md"), "just text").unwrap();
    fs::write(f.user.path().join("bad-yaml.md"), "---\nname: [\n---\nbody").unwrap();
    fs::create_dir_all(f.user.path().join("empty-body")).unwrap();
    fs::write(
        f.user.path().join("empty-body/SKILL.md"),
        "---\nname: empty-body\n---\n\n",
    )
    .unwrap();
    fs::create_dir_all(f.user.path().join("no-skill-md")).unwrap();
    fs::write(
        f.user.path().join("Bad Name.md"),
        "---\nname: Bad Name\n---\nx",
    )
    .unwrap();

    assert_eq!(names(&f.catalog), ["good"]);
}

// ---- 更新 ----

#[tokio::test]
async fn editing_a_file_is_visible_on_the_next_read_without_remount() {
    let f = mount().await;
    write_bundle(f.user.path(), "live", "v1", "");
    assert_eq!(f.catalog.load("live").unwrap(), "v1");

    write_bundle(f.user.path(), "live", "v2", "");
    assert_eq!(f.catalog.load("live").unwrap(), "v2");
    assert_eq!(f.catalog.get("live").unwrap().content, "v2");
}

#[tokio::test]
async fn disable_and_enable_round_trip_persists_to_disk() {
    let f = mount().await;
    write_bundle(f.user.path(), "toggle", "Body.", "");

    let disabled = f.catalog.set_enabled("toggle", false).unwrap();
    assert!(!disabled.enabled());
    assert!(!names_enabled(&f.catalog)[0].1);
    assert!(matches!(
        f.catalog.load("toggle"),
        Err(ExtensionError::Disabled(_))
    ));
    assert_eq!(
        fs::read_to_string(f.state.path().join("skills.json")).unwrap(),
        "{\"version\":2,\"states\":{\"toggle\":\"off\"}}"
    );

    let enabled = f.catalog.set_enabled("toggle", true).unwrap();
    assert!(enabled.enabled());
    assert_eq!(f.catalog.load("toggle").unwrap(), "Body.");
    assert_eq!(
        fs::read_to_string(f.state.path().join("skills.json")).unwrap(),
        "{\"version\":2,\"states\":{}}"
    );
}

/// 磁盘上的技能及其启用状态；随程序发布的内置技能不在这里。
fn names_enabled(catalog: &SkillCatalogService) -> Vec<(String, bool)> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .filter(|skill| skill.scope != skill_command_contracts::ExtensionScope::Builtin)
        .map(|s| {
            let enabled = s.enabled();
            (s.name, enabled)
        })
        .collect()
}

#[tokio::test]
async fn toggling_an_unknown_skill_is_not_found_and_writes_nothing() {
    let f = mount().await;
    assert!(matches!(
        f.catalog.set_enabled("ghost", false),
        Err(ExtensionError::NotFound(_))
    ));
    assert!(!f.state.path().join("skills.json").exists());
}

#[tokio::test]
async fn the_state_file_is_replaced_in_place_and_never_disappears() {
    // A disabled skill must stay disabled across a restart. That holds only if
    // every update leaves a complete state file on disk: an update that removes
    // the old file before renaming the new one into place opens a window in
    // which a crash loses the whole disabled set and re-enables everything.
    let f = mount().await;
    for name in ["a", "b", "c"] {
        write_bundle(f.user.path(), name, "Body.", "");
    }
    let state = f.state.path().join("skills.json");

    for name in ["a", "b", "c"] {
        f.catalog.set_enabled(name, false).unwrap();
        // After every single update the file exists, parses, and is the only
        // file in play: no leftover temporary, and never a missing target.
        assert!(
            state.is_file(),
            "state file vanished while disabling {name}"
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(parsed["version"], 2_i32);
        assert!(
            !f.state.path().join("skills.json.tmp").exists(),
            "temporary file left behind"
        );
    }

    // What a restart reads back is exactly what was committed: a fresh catalogue
    // over the same roots, pointed at the same state file, starts from disk.
    let reloaded = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig {
            user_root: f.user.path().to_owned(),
            project_root: f.project.path().to_owned(),
            additional_root: None,
            state_path: Some(state.clone()),
            max_file_bytes: 64 * 1024,
            tool: None,
            commands: None,
        })
        .unwrap(),
    );
    let enabled: Vec<bool> = reloaded
        .list()
        .unwrap()
        .into_iter()
        .map(|s| s.enabled())
        .collect();
    assert_eq!(enabled, vec![false, false, false]);

    // Re-enabling goes through the same path and must also keep the file intact.
    f.catalog.set_enabled("b", true).unwrap();
    assert!(state.is_file());
    assert_eq!(
        fs::read_to_string(&state).unwrap(),
        "{\"version\":2,\"states\":{\"a\":\"off\",\"c\":\"off\"}}"
    );
}

// ---- 删除（通过移除文件；SDK 的 DELETE 端点做的是同样的事）----

#[tokio::test]
async fn a_flat_file_called_skill_md_in_the_root_is_a_single_file_skill() {
    // The catalogue accepts a plain `SKILL.md` placed directly in the root as a
    // single-file skill. Discovery must record it as flat, never as a bundle:
    // the HTTP delete handler removes a bundle's whole directory, and treating
    // this file as a bundle would recursively delete every skill the user has.
    let f = mount().await;
    write_bundle(f.user.path(), "deploy", "Deploy.", "");
    fs::write(
        f.user.path().join("SKILL.md"),
        "---\nname: root-note\ndescription: a flat skill that happens to be called SKILL.md\n---\nBody.\n",
    )
    .unwrap();

    let listed = f.catalog.list().unwrap();
    let by = |n: &str| listed.iter().find(|s| s.name == n).unwrap();
    assert!(
        !by("root-note").is_bundle,
        "a plain file in the root is flat, not a bundle"
    );
    assert!(
        by("deploy").is_bundle,
        "a <name>/SKILL.md directory is a bundle"
    );
    assert_eq!(
        by("root-note").path,
        format!("{}/SKILL.md", display(f.user.path()))
    );

    // Its default name comes from the file stem, not from the root directory.
    fs::write(
        f.user.path().join("nameless.md"),
        "---\ndescription: d\n---\nBody.\n",
    )
    .unwrap();
    assert!(names(&f.catalog).contains(&"nameless".to_string()));
}

fn display(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[tokio::test]
async fn removing_the_file_removes_the_skill_from_list_and_get() {
    let f = mount().await;
    write_bundle(f.user.path(), "doomed", "Body.", "");
    write_bundle(f.user.path(), "keeper", "Body.", "");
    assert_eq!(names(&f.catalog), ["doomed", "keeper"]);

    fs::remove_dir_all(f.user.path().join("doomed")).unwrap();
    assert_eq!(names(&f.catalog), ["keeper"]);
    assert!(matches!(
        f.catalog.get("doomed"),
        Err(ExtensionError::NotFound(_))
    ));
    assert!(matches!(
        f.catalog.load("doomed"),
        Err(ExtensionError::NotFound(_))
    ));
}

#[tokio::test]
async fn removing_a_flat_file_removes_only_that_file() {
    let f = mount().await;
    write_flat(f.user.path(), "flat", "Body.");
    write_bundle(f.user.path(), "bundled", "Body.", "");

    fs::remove_file(f.user.path().join("flat.md")).unwrap();
    assert_eq!(names(&f.catalog), ["bundled"]);
    assert!(f.user.path().join("bundled/SKILL.md").exists());
}

#[tokio::test]
async fn adding_a_file_after_mount_makes_it_visible_immediately() {
    let f = mount().await;
    assert!(names(&f.catalog).is_empty());
    write_bundle(f.user.path(), "later", "Body.", "");
    assert_eq!(names(&f.catalog), ["later"]);
}

// ---- 优先级 ----

#[tokio::test]
async fn project_overrides_user_and_removing_the_project_one_falls_back_to_user() {
    let f = mount().await;
    write_bundle(f.user.path(), "shared", "user body", "");
    write_bundle(f.project.path(), "shared", "project body", "");
    assert_eq!(f.catalog.load("shared").unwrap(), "project body");
    assert_eq!(
        f.catalog.get("shared").unwrap().summary.scope,
        ExtensionScope::Project
    );

    fs::remove_dir_all(f.project.path().join("shared")).unwrap();
    assert_eq!(f.catalog.load("shared").unwrap(), "user body");
    assert_eq!(
        f.catalog.get("shared").unwrap().summary.scope,
        ExtensionScope::User
    );
}

// ---- 直接构造（不经过 Cordis）----

#[tokio::test]
async fn catalog_can_be_constructed_without_a_state_file() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_bundle(user.path(), "a", "A.", "");
    let catalog = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    );
    assert_eq!(catalog.list().unwrap()[0].name, "a");
    // 没有状态文件时，切换仅在内存中生效，但仍会成功。
    assert!(!catalog.set_enabled("a", false).unwrap().enabled());
    assert!(!catalog.list().unwrap()[0].enabled());
}
