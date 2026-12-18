//! 市场清单的解析规则和来源的解析。

use super::*;
use plugin_management_contracts::Owner;
use std::fs;

const TEAM: &str = r#"{
    "name": "team",
    "owner": {"name": "Platform"},
    "plugins": [
        {"name": "toolkit", "source": "./plugins/toolkit", "version": "1.0"},
        {"name": "remote", "source": {"source": "github", "repo": "owner/repo"}}
    ]
}"#;

fn marketplace_with(manifest: &str) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::TempDir::new().unwrap();
    let root = directory.path().join("team");
    fs::create_dir_all(root.join(".cac-plugin")).unwrap();
    fs::write(
        root.join(".cac-plugin").join(MARKETPLACE_MANIFEST),
        manifest,
    )
    .unwrap();
    (directory, root)
}

#[test]
fn a_marketplace_manifest_is_validated() {
    let manifest = parse_marketplace_manifest(TEAM).unwrap();

    assert_eq!(manifest.name, "team");
    assert_eq!(manifest.owner.as_ref().map(Owner::name), Some("Platform"));
    assert_eq!(manifest.plugins[0].version.as_deref(), Some("1.0.0"));
    assert!(manifest.plugins[1].source.is_some());
    assert!(
        parse_marketplace_manifest(&TEAM.replace("\"name\": \"team\"", "\"name\": \"team.x\""))
            .is_err()
    );
    let duplicate = &TEAM.replace("\"name\": \"remote\"", "\"name\": \"toolkit\"");
    assert!(parse_marketplace_manifest(duplicate).is_err());
    let escaping = &TEAM.replace("./plugins/toolkit", "../outside");
    assert!(parse_marketplace_manifest(escaping).is_err());
    assert!(parse_marketplace_manifest(r#"{"plugins": []}"#).is_err());
    assert!(parse_marketplace_manifest(r#"{"name": "team"}"#).is_err());
}

#[test]
fn a_directory_with_a_manifest_is_a_marketplace() {
    let (_directory, root) = marketplace_with(TEAM);

    let source = resolve_marketplace_source(&root.to_string_lossy(), None).unwrap();

    assert_eq!(
        source,
        LocalSource::Directory {
            root: crate::config::normalize_path(&root),
        }
    );
    assert_eq!(read_marketplace(source.root()).unwrap().plugins.len(), 2);
}

#[test]
fn a_manifest_file_is_a_marketplace_rooted_above_it() {
    let (_directory, root) = marketplace_with(TEAM);
    let file = marketplace_file(&root);
    let loose = tempfile::TempDir::new().unwrap();
    fs::write(loose.path().join("team.json"), TEAM).unwrap();

    let nested = resolve_marketplace_source(&file.to_string_lossy(), None).unwrap();
    let single =
        resolve_marketplace_source(&loose.path().join("team.json").to_string_lossy(), None)
            .unwrap();

    assert_eq!(nested.root(), crate::config::normalize_path(&root));
    assert_eq!(
        single.root(),
        crate::config::normalize_path(loose.path())
    );
    let text = single.read().unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(text.name, "team");
}

#[test]
fn a_directory_without_a_manifest_is_rejected() {
    let directory = tempfile::TempDir::new().unwrap();
    let error = resolve_marketplace_source(&directory.path().to_string_lossy(), None).unwrap_err();

    assert!(matches!(error, PluginError::Invalid(ref field, _) if field == "source"));
}

#[test]
fn remote_sources_are_reported_as_not_supported_yet() {
    for source in [
        "owner/repo",
        "https://example.com/marketplace.json",
        "git@github.com:owner/repo.git",
        "npm:@scope/marketplace",
    ] {
        let error = resolve_marketplace_source(source, None).unwrap_err();
        assert!(
            matches!(error, PluginError::Unsupported(_)),
            "{source}: {error}"
        );
    }
    assert!(resolve_marketplace_source("", None).is_err());
}

#[test]
fn a_relative_path_is_resolved_against_the_base_directory() {
    let (directory, root) = marketplace_with(TEAM);
    let base = directory.path().join("base");
    fs::create_dir_all(&base).unwrap();

    let source = resolve_marketplace_source("../team", Some(&base)).unwrap();

    assert_eq!(source.root(), crate::config::normalize_path(&root));
    let error = resolve_marketplace_source("../missing", Some(&base)).unwrap_err();
    assert!(matches!(error, PluginError::NotFound(_)));
}

#[test]
fn a_short_relative_path_that_exists_is_a_local_source() {
    let (directory, root) = marketplace_with(TEAM);
    let base = directory.path().join("base");
    fs::create_dir_all(&base).unwrap();
    let link = base.join("owner");
    fs::create_dir_all(&link).unwrap();
    fs::write(link.join("repo"), "not a directory").unwrap();
    let _ = root;

    let error = resolve_marketplace_source("owner/repo", Some(&base)).unwrap_err();

    // 路径存在但不是市场：按本地来源处理并报告它不是目录或 JSON 文件，而不是
    // 当作 GitHub 的简写。
    assert!(matches!(error, PluginError::Invalid(ref field, _) if field == "source"));
}

#[test]
fn plugin_sources_are_relative_to_the_marketplace() {
    let manifest = parse_marketplace_manifest(TEAM).unwrap();
    let described = parse_marketplace_manifest(
        r#"{"name":"team","plugins":[
            {"name":"a"},
            {"name":"b","source":{"source":"directory","path":"./vendor/b"}},
            {"name":"c","source":{"source":"file","path":"./vendor/c.zip"}}
        ]}"#,
    )
    .unwrap();

    assert_eq!(
        local_plugin_path(&manifest.plugins[0]).unwrap(),
        PathBuf::from("plugins/toolkit")
    );
    assert_eq!(
        local_plugin_path(&described.plugins[0]).unwrap(),
        PathBuf::from("plugins/a")
    );
    assert_eq!(
        local_plugin_path(&described.plugins[1]).unwrap(),
        PathBuf::from("vendor").join("b")
    );
    assert_eq!(
        local_plugin_path(&described.plugins[2]).unwrap(),
        PathBuf::from("vendor").join("c.zip")
    );
    assert!(matches!(
        local_plugin_path(&manifest.plugins[1]),
        Err(PluginError::Unsupported(_))
    ));
}
