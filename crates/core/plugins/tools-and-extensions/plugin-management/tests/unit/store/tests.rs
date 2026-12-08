//! 记录文件的读写。

use super::*;
use crate::config::{INSTALLED_FILE, MARKETPLACES_FILE};

fn entry(scope: PluginScope, version: &str, project: Option<&str>) -> InstallEntry {
    InstallEntry {
        scope,
        install_path: PathBuf::from("/cache").join(version),
        version: version.to_owned(),
        installed_at: "2026-12-08T00:00:00Z".to_owned(),
        last_updated: "2026-12-08T00:00:00Z".to_owned(),
        git_commit_sha: None,
        project_path: project.map(PathBuf::from),
    }
}

#[test]
fn damaged_records_keep_their_valid_entries() {
    let loaded = InstalledRecords::parse(
        r#"{
            "version": 2,
            "plugins": {
                "toolkit@team": [
                    {"scope":"user","installPath":"/cache/1.0.0","version":"1.0.0","installedAt":"a","lastUpdated":"b"},
                    {"scope":"user"}
                ],
                "not-an-id": [{"scope":"user","installPath":"/x","version":"1","installedAt":"a","lastUpdated":"b"}],
                "solo@team": {"scope":"local","installPath":"/cache/2.0.0","version":"2.0.0","installedAt":"a","lastUpdated":"b","projectPath":"/p"}
            }
        }"#,
    );

    assert_eq!(loaded.issues.len(), 2, "{:?}", loaded.issues);
    assert!(
        loaded
            .issues
            .iter()
            .any(|issue| issue.contains("not-an-id"))
    );
    assert!(
        loaded
            .issues
            .iter()
            .any(|issue| issue.contains("an install of toolkit@team"))
    );
    assert_eq!(loaded.value.plugins.len(), 2);
    assert_eq!(loaded.value.entries("toolkit@team").len(), 1);
    assert_eq!(
        loaded.value.entries("solo@team")[0].scope,
        PluginScope::Local
    );
    assert_eq!(InstalledRecords::parse("not json").issues.len(), 1);
    assert_eq!(
        InstalledRecords::parse("{\"other\":1}").value,
        InstalledRecords::default()
    );
}

#[test]
fn a_missing_file_is_an_empty_record() {
    let directory = tempfile::TempDir::new().unwrap();

    let loaded = InstalledRecords::load(&directory.path().join(INSTALLED_FILE));

    assert_eq!(loaded.value, InstalledRecords::default());
    assert!(loaded.issues.is_empty());
}

#[test]
fn installs_are_keyed_by_scope_and_project() {
    let mut records = InstalledRecords::default();
    records.upsert("toolkit@team", entry(PluginScope::User, "1.0.0", None));
    records.upsert("toolkit@team", entry(PluginScope::User, "2.0.0", None));
    records.upsert(
        "toolkit@team",
        entry(PluginScope::Local, "1.0.0", Some("/one")),
    );
    records.upsert(
        "toolkit@team",
        entry(PluginScope::Local, "1.0.0", Some("/two")),
    );

    assert_eq!(records.entries("toolkit@team").len(), 3);
    assert_eq!(records.entries("toolkit@team")[0].version, "2.0.0");

    let removed = records
        .remove("toolkit@team", PluginScope::Local, Some(Path::new("/one")))
        .unwrap();
    assert_eq!(removed.project_path.as_deref(), Some(Path::new("/one")));
    assert_eq!(records.entries("toolkit@team").len(), 2);
    assert!(
        records
            .remove("toolkit@team", PluginScope::Project, None)
            .is_none()
    );
    assert!(
        records
            .remove("missing@team", PluginScope::User, None)
            .is_none()
    );

    assert!(records.retain(|_, entry| entry.version != "2.0.0"));
    assert!(!records.retain(|_, entry| entry.version != "2.0.0"));
    assert_eq!(records.entries("toolkit@team").len(), 1);
}

#[test]
fn records_survive_a_round_trip_through_the_file() {
    let directory = tempfile::TempDir::new().unwrap();
    let path = directory.path().join("records").join(INSTALLED_FILE);
    let mut records = InstalledRecords::default();
    records.upsert(
        "toolkit@team",
        entry(PluginScope::Project, "1.2.0", Some("/p")),
    );

    records.save(&path).unwrap();

    let loaded = InstalledRecords::load(&path);
    assert_eq!(loaded.value, records);
    assert!(loaded.issues.is_empty());
    let text = std::fs::read_to_string(&path).unwrap();
    let document: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(document["version"], serde_json::json!(2_u64));
    assert_eq!(document["plugins"]["toolkit@team"][0]["scope"], "project");
    assert_eq!(document["plugins"]["toolkit@team"][0]["projectPath"], "/p");
    assert!(
        document["plugins"]["toolkit@team"][0]
            .get("gitCommitSha")
            .is_none()
    );
}

#[test]
fn a_registry_skips_entries_it_cannot_read() {
    let loaded = MarketplaceRegistry::parse(
        r#"{
            "team": {"source": {"source": "directory", "path": "/markets/team"}, "installLocation": "/cache/team", "autoUpdate": true},
            "broken": {"installLocation": "/cache/x"}
        }"#,
    );

    assert_eq!(loaded.issues.len(), 1);
    let team = &loaded.value.marketplaces["team"];
    assert!(team.auto_update);
    assert_eq!(team.source.source, "directory");
    assert!(!loaded.value.marketplaces.contains_key("broken"));

    let directory = tempfile::TempDir::new().unwrap();
    let path = directory.path().join(MARKETPLACES_FILE);
    loaded.value.save(&path).unwrap();
    assert_eq!(MarketplaceRegistry::load(&path).value, loaded.value);
}
