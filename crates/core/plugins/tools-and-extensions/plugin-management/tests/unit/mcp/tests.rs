//! 插件携带的 MCP 服务器的声明读取与配置转换。

use super::*;
use crate::manifest::parse_plugin_manifest;

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// 一个带清单的插件目录。
fn plugin(manifest: &str) -> (tempfile::TempDir, PathBuf, PluginManifest) {
    let directory = tempfile::TempDir::new().unwrap();
    let root = directory.path().to_path_buf();
    write(&root, ".cac-plugin/plugin.json", manifest);
    let manifest = parse_plugin_manifest(manifest).unwrap();
    (directory, root, manifest)
}

/// 声明里的服务器名称，按名称排序。
fn names(declarations: &McpDeclarations) -> Vec<String> {
    declarations.names().map(str::to_owned).collect()
}

fn directories() -> PluginDirectories {
    PluginDirectories {
        root: PathBuf::from("/plugins/cache/team/toolkit/1.0.0"),
        data: PathBuf::from("/plugins/data/team/toolkit"),
    }
}

#[test]
fn servers_come_from_the_plugin_root_and_from_the_manifest() {
    let (_directory, root, manifest) =
        plugin(r#"{"name":"toolkit","mcpServers":{"extra":"./servers/extra.json"}}"#);
    write(
        &root,
        ".mcp.json",
        r#"{"notes":{"type":"stdio","command":"notes-server"}}"#,
    );
    write(
        &root,
        "servers/extra.json",
        r#"{"extra":{"type":"http","url":"https://example.com/mcp"}}"#,
    );

    let declarations = McpDeclarations::load(&root, &manifest);

    assert_eq!(names(&declarations), ["extra", "notes"]);
}

#[test]
fn declarations_in_the_manifest_override_the_plugin_root_file() {
    let (_directory, root, manifest) = plugin(
        r#"{"name":"toolkit","mcpServers":{"notes":{"type":"stdio","command":"the-declared-one"}}}"#,
    );
    write(
        &root,
        ".mcp.json",
        r#"{"notes":{"type":"stdio","command":"the-root-one"}}"#,
    );

    let declarations = McpDeclarations::load(&root, &manifest);

    assert_eq!(names(&declarations), ["notes"]);
    let (transport, _) = declarations.transport("notes", &directories()).unwrap();
    assert!(matches!(
        transport,
        McpTransportConfig::Stdio { ref command, .. } if command == "the-declared-one"
    ));
}

#[test]
fn a_plugin_without_servers_declares_none() {
    let (_directory, root, manifest) = plugin(r#"{"name":"bare"}"#);

    assert_eq!(
        McpDeclarations::load(&root, &manifest),
        McpDeclarations::default()
    );
    // 文件不是对象时，它不提供任何服务器。
    write(&root, ".mcp.json", "[1, 2]");
    assert_eq!(McpDeclarations::load(&root, &manifest).names().count(), 0);
}

#[test]
fn a_local_server_may_leave_out_its_type() {
    let (_directory, root, manifest) = plugin(
        r#"{"name":"toolkit","mcpServers":{"local":{"command":"node","args":["server.js"]}}}"#,
    );

    let declarations = McpDeclarations::load(&root, &manifest);

    let (transport, overrides) = declarations.transport("local", &directories()).unwrap();
    let McpTransportConfig::Stdio { command, args, .. } = transport else {
        panic!("the server uses a stdio transport");
    };
    assert_eq!(command, "node");
    assert_eq!(args, ["server.js"]);
    assert!(overrides.is_empty());
}

#[test]
fn tool_overrides_are_kept() {
    let (_directory, root, manifest) = plugin(
        r#"{"name":"toolkit","mcpServers":{"srv":{"type":"stdio","command":"srv","tools":[{"name":"slow","enabled":false},{"name":"echo","description":"Repeat the text"}]}}}"#,
    );

    let declarations = McpDeclarations::load(&root, &manifest);

    let (_, overrides) = declarations.transport("srv", &directories()).unwrap();
    assert_eq!(overrides.len(), 2);
    assert!(!overrides[0].enabled);
    assert_eq!(overrides[1].description.as_deref(), Some("Repeat the text"));
    assert!(overrides[1].enabled);
}

#[test]
fn variables_are_replaced_by_the_plugin_directories() {
    let (_directory, root, manifest) = plugin(
        r#"{"name":"toolkit","mcpServers":{
            "local":{"type":"stdio","command":"${CODEAGENT3_PLUGIN_ROOT}/bin/server","args":["--home","${CODEAGENT3_PLUGIN_DATA}"],"env":{"ROOT":"${CLAUDE_PLUGIN_ROOT}","KEEP":"${CODEAGENT3_PLUGIN_ROOT}/keep"}},
            "remote":{"type":"http","url":"https://example.com/${CODEAGENT3_PLUGIN_ROOT}","headers":{"X-Root":"${CODEAGENT3_PLUGIN_DATA}"}}
        }}"#,
    );
    let directories = directories();

    let declarations = McpDeclarations::load(&root, &manifest);

    let root = directories.root.to_string_lossy().into_owned();
    let data = directories.data.to_string_lossy().into_owned();
    let (local, _) = declarations.transport("local", &directories).unwrap();
    let McpTransportConfig::Stdio { command, args, env } = local else {
        panic!("the local server uses a stdio transport: {local:?}");
    };
    assert_eq!(command, format!("{root}/bin/server"));
    assert_eq!(args, ["--home".to_owned(), data.clone()]);
    assert_eq!(env["ROOT"], root);
    assert_eq!(env["KEEP"], format!("{root}/keep"));
    let (remote, _) = declarations.transport("remote", &directories).unwrap();
    let McpTransportConfig::Http { url, headers } = remote else {
        panic!("the remote server uses an http transport: {remote:?}");
    };
    assert_eq!(url, format!("https://example.com/{root}"));
    assert_eq!(headers["X-Root"], data);
}

#[test]
fn local_servers_receive_the_plugin_directories_as_environment() {
    let (_directory, root, manifest) = plugin(
        r#"{"name":"toolkit","mcpServers":{"local":{"command":"node","env":{"CODEAGENT3_PLUGIN_ROOT":"/configured"}}}}"#,
    );
    let directories = directories();

    let declarations = McpDeclarations::load(&root, &manifest);

    let (transport, _) = declarations.transport("local", &directories).unwrap();
    let McpTransportConfig::Stdio { env, .. } = transport else {
        panic!("the server uses a stdio transport");
    };
    // 配置里写出的值保留，没有写的由插件的位置补上。
    assert_eq!(env["CODEAGENT3_PLUGIN_ROOT"], "/configured");
    assert_eq!(
        env["CODEAGENT3_PLUGIN_DATA"],
        directories.data.to_string_lossy()
    );
}

#[test]
fn an_invalid_server_reports_a_reason() {
    let (_directory, root, manifest) = plugin(
        r#"{"name":"toolkit","mcpServers":{
            "no_command":{"type":"stdio"},
            "not_an_object":"node",
            "bad_tools":{"type":"stdio","command":"node","tools":"echo"}
        }}"#,
    );
    let declarations = McpDeclarations::load(&root, &manifest);

    let reason = declarations
        .transport("no_command", &directories())
        .unwrap_err();
    assert!(reason.contains("command"), "{reason}");
    let reason = declarations
        .transport("not_an_object", &directories())
        .unwrap_err();
    assert!(reason.contains("object"), "{reason}");
    let reason = declarations
        .transport("bad_tools", &directories())
        .unwrap_err();
    assert!(reason.contains("tools"), "{reason}");
    let reason = declarations
        .transport("missing", &directories())
        .unwrap_err();
    assert!(reason.contains("does not declare"), "{reason}");
}

#[test]
fn registered_names_carry_the_plugin() {
    assert_eq!(
        McpDeclarations::registered_name("toolkit", "notes"),
        "plugin:toolkit:notes"
    );
}
