//! 清单的解析规则和组件的发现。

use super::*;
use crate::mcp::McpDeclarations;
use std::fs;

/// 一个插件声明的 MCP 服务器的名称，不带前缀。
fn names(declarations: &McpDeclarations) -> Vec<String> {
    declarations.names().map(str::to_owned).collect()
}

fn plugin_with(manifest: &str) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::TempDir::new().unwrap();
    let root = directory.path().to_path_buf();
    let manifests = root.join(".cac-plugin");
    fs::create_dir_all(&manifests).unwrap();
    fs::write(manifests.join("plugin.json"), manifest).unwrap();
    (directory, root)
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[test]
fn names_follow_the_rule_shared_with_skills_and_commands() {
    assert!(validate_name("toolkit").is_ok());
    assert!(validate_name("Code_Agent-2").is_ok());
    for name in [
        "",
        "-lead",
        "_lead",
        "has.dot",
        "has:colon",
        "../up",
        "with space",
    ] {
        assert!(validate_name(name).is_err(), "{name}");
    }
    assert!(validate_name(&"a".repeat(65)).is_err());
    assert!(validate_name(&"a".repeat(64)).is_ok());
}

#[test]
fn versions_are_completed_to_semantic_versions() {
    assert_eq!(normalize_version("1"), Ok("1.0.0".to_owned()));
    assert_eq!(normalize_version("1.2"), Ok("1.2.0".to_owned()));
    assert_eq!(
        normalize_version(" 2.0.0-beta.1 "),
        Ok("2.0.0-beta.1".to_owned())
    );
    assert!(normalize_version("latest").is_err());
    assert!(normalize_version("1..2").is_err());
    assert!(normalize_version("").is_err());
}

#[test]
fn a_manifest_is_rejected_when_its_fields_break_the_rules() {
    assert!(parse_plugin_manifest(r#"{"name":"toolkit"}"#).is_ok());
    for (manifest, field) in [
        (r#"{"version":"1.0.0"}"#, "plugin.json"),
        (r#"{"name":"bad.name"}"#, "plugin.json"),
        (r#"{"name":"x","version":"latest"}"#, "plugin.json"),
        (
            r#"{"name":"x","dependencies":["dep@bad.market"]}"#,
            "plugin.json",
        ),
        (r#"{"name":"x","skills":"../outside"}"#, "skills"),
        (r#"{"name":"x","agents":["/absolute"]}"#, "agents"),
        (r#"{"name":"x","commands":".."}"#, "commands"),
        (
            r#"{"name":"x","mcpServers":["/etc/mcp.json"]}"#,
            "mcpServers",
        ),
        (r#"{"name":"x","commands":{"ghost":{}}}"#, "plugin.json"),
        (r#"{"name":"not json"#, "plugin.json"),
    ] {
        let error = parse_plugin_manifest(manifest)
            .err()
            .unwrap_or_else(|| panic!("{manifest} must be rejected"));
        assert!(
            matches!(error, PluginError::Invalid(ref invalid, _) if invalid == field),
            "{manifest}: {error}"
        );
    }
}

#[test]
fn a_manifest_keeps_what_it_does_not_interpret() {
    let manifest = parse_plugin_manifest(
        r#"{"name":"toolkit","version":"1.0","userConfig":{"token":{"type":"string"}},"unknown":true}"#,
    )
    .unwrap();

    assert_eq!(manifest.version.as_deref(), Some("1.0.0"));
    assert_eq!(
        manifest.extra.get("unknown"),
        Some(&serde_json::Value::Bool(true))
    );
    assert!(manifest.extra.contains_key("userConfig"));
}

#[test]
fn components_are_discovered_from_the_default_locations() {
    let (_directory, root) =
        plugin_with(r#"{"name":"toolkit","commands":{"hello":{"content":"Say hello."}}}"#);
    write(
        &root,
        "skills/review/SKILL.md",
        "---\nname: review\n---\nReview.\n",
    );
    write(
        &root,
        "skills/deep/nested/SKILL.md",
        "---\nname: nested\n---\nNested.\n",
    );
    write(&root, "skills/not-a-skill/README.md", "ignored");
    write(
        &root,
        "commands/deploy.md",
        "---\ndescription: Deploy\n---\nDeploy.\n",
    );
    write(
        &root,
        "commands/ops/rollback.md",
        "---\ndescription: Rollback\n---\nRollback.\n",
    );
    write(&root, "commands/notes.txt", "ignored");
    write(
        &root,
        "agents/reviewer.md",
        "---\nname: reviewer\n---\nReview.\n",
    );
    write(&root, "agents/nested/ignored.md", "ignored");
    write(
        &root,
        "agents/nested/agent.md",
        "---\nname: nested-agent\n---\nNested agent.\n",
    );
    write(
        &root,
        "agents/nested/deep/reader.md",
        "---\nname: deep-reader\n---\nDeep reader.\n",
    );
    write(&root, "hooks/hooks.json", "{\"hooks\":{\"PreToolUse\":[]}}");
    write(
        &root,
        ".mcp.json",
        r#"{"fs":{"command":"fs-server"},"time":{}}"#,
    );
    write(&root, "output-styles/formal.md", "Formal.");
    write(&root, "workflows/release.js", "export default {};");
    let manifest = read_plugin_manifest(&root).unwrap();

    let (components, issues) = discover_components(&root, &manifest);

    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(components.skills, ["deep:nested", "review"]);
    assert_eq!(components.commands, ["deploy", "hello", "ops:rollback"]);
    assert_eq!(
        components.agents,
        ["nested:deep:deep-reader", "nested:nested-agent", "reviewer"]
    );
    assert_eq!(components.hooks, ["hooks.json"]);
    // MCP 服务器不在这里列出：它们的名称带插件前缀，由插件目录在检查配置后给出。
    assert!(components.mcp_servers.is_empty());
    assert_eq!(
        names(&McpDeclarations::load(&root, &manifest)),
        ["fs", "time"]
    );
    assert_eq!(components.output_styles, ["formal"]);
    assert_eq!(components.workflows, ["release"]);
}

#[test]
fn a_plugin_without_optional_components_has_no_issues() {
    let (_directory, root) = plugin_with(r#"{"name":"bare"}"#);
    let manifest = read_plugin_manifest(&root).unwrap();

    let (components, issues) = discover_components(&root, &manifest);

    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(components, PluginComponents::default());
}

#[test]
fn declared_locations_are_reported_when_they_are_missing() {
    let (_directory, root) =
        plugin_with(r#"{"name":"toolkit","skills":"./nope","mcpServers":"./mcp.json"}"#);
    let manifest = read_plugin_manifest(&root).unwrap();

    let (components, issues) = discover_components(&root, &manifest);

    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("skills location"), "{issues:?}");
    assert!(components.mcp_servers.is_empty());
}

#[test]
fn declared_locations_replace_the_default_ones() {
    let (_directory, root) = plugin_with(
        r#"{"name":"toolkit","skills":["./more-skills"],"commands":"./prompts","mcpServers":"./servers.json"}"#,
    );
    write(
        &root,
        "skills/ignored/SKILL.md",
        "---\nname: ignored\n---\nIgnored.\n",
    );
    write(
        &root,
        "more-skills/extra/SKILL.md",
        "---\nname: extra\n---\nExtra.\n",
    );
    write(
        &root,
        "prompts/greet.md",
        "---\ndescription: Greet\n---\nHi.\n",
    );
    write(&root, "servers.json", r#"{"docs":{}}"#);
    let manifest = read_plugin_manifest(&root).unwrap();

    let (components, issues) = discover_components(&root, &manifest);

    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(components.skills, ["extra"]);
    assert_eq!(components.commands, ["greet"]);
    assert_eq!(names(&McpDeclarations::load(&root, &manifest)), ["docs"]);
}

#[test]
fn a_plugin_without_a_manifest_is_rejected() {
    let directory = tempfile::TempDir::new().unwrap();

    let error = read_plugin_manifest(directory.path()).unwrap_err();

    assert!(matches!(error, PluginError::Invalid(ref field, _) if field == "plugin.json"));
}
