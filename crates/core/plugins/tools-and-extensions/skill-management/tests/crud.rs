//! Basic CRUD behaviour of the skill catalogue over a real file layout.
//!
//! Exercises only `SkillCatalogService` — the public Cordis interface other
//! plugins consume. No slash registry, no HTTP. Files are built in a temp
//! dir and the catalogue is driven the way a plugin author would.

use codeagent_plugin_skill_management::{SkillCatalog, SkillConfig, SkillPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use skill_command_contracts::SkillCatalogService;
use skill_command_contracts::{ExtensionError, ExtensionScope};
use std::{fs, path::Path, sync::Arc};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// Directory bundle: `<root>/<name>/SKILL.md`.
fn write_bundle(root: &Path, name: &str, body: &str, extra: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n{extra}---\n{body}\n"),
    )
    .unwrap();
}

/// Flat file: `<root>/<name>.md`.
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
                    state_path: Some(state.path().join("skills.json")),
                    max_file_bytes: 64 * 1024,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let catalog = runtime
        .context()
        .lookup_service::<SkillCatalogService>()
        .unwrap();
    Fixture {
        _runtime: runtime,
        catalog,
        user,
        project,
        state,
    }
}

fn names(catalog: &SkillCatalogService) -> Vec<String> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect()
}

// --- Read ------------------------------------------------------------------

#[tokio::test]
async fn list_is_empty_when_no_files_exist() {
    let f = mount().await;
    assert!(f.catalog.list().unwrap().is_empty());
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
    assert!(by("safe-edit").enabled);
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

// --- Bad input -------------------------------------------------------------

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

// --- Update ----------------------------------------------------------------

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
    assert!(!disabled.enabled);
    assert!(!names_enabled(&f.catalog)[0].1);
    assert!(matches!(
        f.catalog.load("toggle"),
        Err(ExtensionError::Disabled(_))
    ));
    assert_eq!(
        fs::read_to_string(f.state.path().join("skills.json")).unwrap(),
        "{\"version\":1,\"disabled\":[\"toggle\"]}"
    );

    let enabled = f.catalog.set_enabled("toggle", true).unwrap();
    assert!(enabled.enabled);
    assert_eq!(f.catalog.load("toggle").unwrap(), "Body.");
    assert_eq!(
        fs::read_to_string(f.state.path().join("skills.json")).unwrap(),
        "{\"version\":1,\"disabled\":[]}"
    );
}

fn names_enabled(catalog: &SkillCatalogService) -> Vec<(String, bool)> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.enabled))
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

// --- Delete (via file removal; the SDK DELETE endpoint does the same) ------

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

// --- Precedence ------------------------------------------------------------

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

// --- Direct construction (no Cordis) ---------------------------------------

#[tokio::test]
async fn catalog_can_be_constructed_without_a_state_file() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_bundle(user.path(), "a", "A.", "");
    let catalog = SkillCatalogService::new(
        SkillCatalog::load(&SkillConfig::new(user.path(), project.path())).unwrap(),
    );
    assert_eq!(catalog.list().unwrap()[0].name, "a");
    // Without a state path, toggles are in-memory only and still succeed.
    assert!(!catalog.set_enabled("a", false).unwrap().enabled);
    assert!(!catalog.list().unwrap()[0].enabled);
}
