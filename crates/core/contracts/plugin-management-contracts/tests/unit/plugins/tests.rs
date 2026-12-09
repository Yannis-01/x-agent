//! 领域类型对清单里各种写法的解析。

use super::*;
use serde_json::json;

#[test]
fn a_manifest_accepts_every_documented_shape_of_its_fields() {
    let manifest: PluginManifest = serde_json::from_value(json!({
        "name": "toolkit",
        "version": "1.2.0",
        "author": {"name": "Ada", "email": "ada@example.com"},
        "keywords": ["ci"],
        "dependencies": ["lint", "fmt@tools", {"name": "deploy", "marketplace": "ops"}],
        "mcpServers": {"fs": {"command": "fs-server"}},
        "commands": {
            "review": {"source": "./commands/review.md"},
            "hello": {"content": "Say hello."}
        },
        "skills": ["./skills", "./extra-skills"],
        "homepage": "https://example.com",
        "custom": {"anything": ["x"]}
    }))
    .unwrap();

    assert_eq!(manifest.name, "toolkit");
    assert_eq!(manifest.version.as_deref(), Some("1.2.0"));
    assert_eq!(
        manifest.author.as_ref().map(PluginAuthor::name),
        Some("Ada")
    );
    assert_eq!(manifest.dependencies.len(), 3);
    assert_eq!(manifest.dependencies[1].name(), "fmt");
    assert_eq!(manifest.dependencies[1].marketplace(), Some("tools"));
    assert_eq!(manifest.dependencies[2].marketplace(), Some("ops"));
    assert!(matches!(
        manifest.mcp_servers,
        Some(McpServersDeclaration::Inline(_))
    ));
    assert!(matches!(
        manifest.commands,
        Some(CommandsDeclaration::Entries(_))
    ));
    let skill_paths = manifest
        .skills
        .as_ref()
        .map(|paths| paths.paths().to_vec())
        .unwrap_or_default();
    assert_eq!(skill_paths, ["./skills", "./extra-skills"]);
    assert_eq!(
        manifest
            .extra
            .get("custom")
            .and_then(|value| value.get("anything")),
        Some(&json!(["x"]))
    );
}

#[test]
fn a_manifest_tolerates_a_plain_author_and_repository() {
    let manifest: PluginManifest = serde_json::from_value(json!({
        "name": "solo",
        "author": "Grace",
        "repository": "https://example.com/solo.git"
    }))
    .unwrap();

    assert_eq!(manifest.author, Some(PluginAuthor::Name("Grace".into())));
    assert!(matches!(
        manifest.repository,
        Some(TextOrStructure::Text(_))
    ));
    assert!(manifest.dependencies.is_empty());
    assert!(manifest.commands.is_none());
    assert!(manifest.extra.is_empty());
}

#[test]
fn a_manifest_without_a_name_is_rejected() {
    let parsed = serde_json::from_value::<PluginManifest>(json!({"version": "1.0.0"}));

    assert!(parsed.is_err());
}

#[test]
fn a_dependency_splits_at_its_last_at_sign() {
    let qualified = PluginDependency::Text("deploy@ops".into());
    let bare = PluginDependency::Text("lint".into());

    assert_eq!(qualified.name(), "deploy");
    assert_eq!(qualified.marketplace(), Some("ops"));
    assert_eq!(bare.name(), "lint");
    assert_eq!(bare.marketplace(), None);
    assert_eq!(split_plugin_id("a@b@c"), Some(("a@b", "c")));
    assert_eq!(split_plugin_id("toolkit"), None);
    assert_eq!(split_plugin_id("@team"), None);
    assert_eq!(plugin_id("toolkit", "team"), "toolkit@team");
}

#[test]
fn a_marketplace_manifest_keeps_local_and_described_sources() {
    let marketplace: MarketplaceManifest = serde_json::from_value(json!({
        "name": "team",
        "owner": {"name": "Platform", "url": "https://example.com"},
        "plugins": [
            {
                "name": "toolkit",
                "source": "./plugins/toolkit",
                "version": "1.0.0",
                "category": "dev",
                "tags": ["ci"],
                "strict": true
            },
            {
                "name": "remote",
                "source": {"source": "github", "repo": "owner/repo", "ref": "main"}
            }
        ],
        "forceRemoveDeletedPlugins": true,
        "allowCrossMarketplaceDependenciesOn": ["ops"],
        "metadata": {"owner-team": "platform"}
    }))
    .unwrap();

    assert_eq!(
        marketplace.owner.as_ref().map(Owner::name),
        Some("Platform")
    );
    assert_eq!(
        marketplace.plugins[0].source,
        Some(PluginSource::Relative("./plugins/toolkit".into()))
    );
    assert_eq!(marketplace.plugins[0].strict, Some(true));
    assert!(matches!(
        marketplace.plugins[1].source,
        Some(PluginSource::Described {
            ref source,
            ref repo,
            ..
        }) if source == "github" && repo.as_deref() == Some("owner/repo")
    ));
    assert!(marketplace.force_remove_deleted_plugins);
    assert_eq!(marketplace.allow_cross_marketplace_dependencies_on, ["ops"]);
    assert_eq!(
        marketplace
            .metadata
            .get("owner-team")
            .and_then(|value| value.as_str()),
        Some("platform")
    );
}

#[test]
fn a_marketplace_manifest_requires_a_name_and_its_plugins() {
    assert!(serde_json::from_value::<MarketplaceManifest>(json!({"plugins": []})).is_err());
    assert!(serde_json::from_value::<MarketplaceManifest>(json!({"name": "team"})).is_err());
    assert!(
        serde_json::from_value::<MarketplaceManifest>(json!({"name": "team", "plugins": []}))
            .is_ok()
    );
}

#[test]
fn scopes_use_their_wire_names_in_both_directions() {
    assert_eq!(PluginScope::parse(" Local "), Some(PluginScope::Local));
    assert_eq!(PluginScope::parse(" MANAGED "), Some(PluginScope::Managed));
    assert_eq!(PluginScope::parse("additional"), None);
    assert_eq!(
        serde_json::to_string(&PluginScope::Project).unwrap(),
        "\"project\""
    );
    assert_eq!(
        serde_json::from_str::<PluginScope>("\"user\"").unwrap(),
        PluginScope::User
    );
    assert!(PluginScope::Local.priority() > PluginScope::Project.priority());
    assert!(PluginScope::Project.priority() > PluginScope::User.priority());
}

#[test]
fn a_marketplace_source_omits_fields_it_does_not_have() {
    let source = MarketplaceSource {
        source: DIRECTORY_SOURCE.to_owned(),
        path: Some("C:/markets/team".to_owned()),
        url: None,
        repo: None,
    };

    let text = serde_json::to_string(&source).unwrap();

    assert_eq!(text, r#"{"source":"directory","path":"C:/markets/team"}"#);
    assert_eq!(
        serde_json::from_str::<MarketplaceSource>(&text).unwrap(),
        source
    );
    assert_eq!(BUILTIN_MARKETPLACE, "builtin");
}
