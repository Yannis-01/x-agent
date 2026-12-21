//! 内置命令 `/reload`：参数的解析，以及它通过注册表派发重载事件、汇总结果
//! 的行为。

use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use codeagent_plugin_slash_command::{
    RELOAD_COMMAND_NAME, ReloadInvocation, SlashCommandPlugin, parse_reload_arguments,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::CancellationToken;
use core_runtime_services::server_lifecycle::{ReloadScope, ReloadType};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandRegistryService, SlashCommandResult,
};
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::runtime::Handle;

fn types(names: &[&str]) -> Vec<ReloadType> {
    names
        .iter()
        .map(|name| {
            ReloadType::ALL
                .iter()
                .find(|target| target.as_str() == *name)
                .unwrap()
        })
        .copied()
        .collect()
}

#[test]
fn no_arguments_reloads_every_type_in_the_canonical_order() {
    let invocation = parse_reload_arguments("").unwrap();
    assert_eq!(invocation, ReloadInvocation::default());
    assert_eq!(invocation.types, ReloadType::ALL.to_vec());
    assert_eq!(invocation.scope, ReloadScope::All);
}

#[test]
fn listed_types_are_deduplicated_and_sorted_and_the_scope_can_be_given() {
    let invocation = parse_reload_arguments("MCP, skills mcp").unwrap();
    assert_eq!(invocation.types, types(&["skills", "mcp"]));
    assert_eq!(invocation.scope, ReloadScope::All);

    let invocation = parse_reload_arguments("skills scope=project").unwrap();
    assert_eq!(invocation.types, types(&["skills"]));
    assert_eq!(invocation.scope, ReloadScope::Project);

    // 只给出作用域时，对这个作用域重载全部类型。
    let invocation = parse_reload_arguments("user").unwrap();
    assert_eq!(invocation.types, ReloadType::ALL.to_vec());
    assert_eq!(invocation.scope, ReloadScope::User);
}

#[test]
fn unknown_arguments_and_scopes_are_rejected() {
    let error = parse_reload_arguments("hooks").unwrap_err();
    assert!(error.contains("unknown argument \"hooks\""), "{error}");
    assert!(
        error.contains("skills, commands, agents, extensions, mcp, plugins"),
        "{error}"
    );
    let error = parse_reload_arguments("scope=team").unwrap_err();
    assert!(error.contains("unknown scope \"team\""), "{error}");
}

fn write_skill(root: &Path, name: &str, body: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n---\n{body}\n"),
    )
    .unwrap();
}

fn context() -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

/// 挂载斜杠命令插件和技能插件；技能插件订阅 `skills` 类型的重载。
async fn mount(user: &Path) -> (Runtime, TempDir, Arc<SlashCommandRegistryService>) {
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(PreparedPlugin::prepare(SlashCommandPlugin, ()).unwrap())
        .await
        .unwrap();
    context
        .spawn(
            PreparedPlugin::prepare(
                SkillPlugin,
                SkillConfig {
                    user_root: user.to_owned(),
                    project_root: directory.path().join("project"),
                    additional_root: None,
                    state_path: None,
                    max_file_bytes: 64 * 1024,
                    tool: None,
                    commands: None,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let registry = context
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    (runtime, directory, registry)
}

#[tokio::test]
async fn the_plugin_registers_the_builtin_command() {
    let user = TempDir::new().unwrap();
    let (_runtime, _directory, registry) = mount(user.path()).await;
    let listed = registry.list();
    let builtin = listed
        .iter()
        .find(|command| command.name == RELOAD_COMMAND_NAME)
        .expect("/reload is registered by the plugin");
    assert!(builtin.description.contains("scope=user|project|all"));
    assert!(builtin.aliases.is_empty());
    assert_eq!(
        builtin.origin,
        skill_command_contracts::SlashCommandOrigin::Other
    );
}

#[tokio::test]
async fn reload_dispatches_the_requested_types_and_reports_the_results() {
    let user = TempDir::new().unwrap();
    write_skill(user.path(), "deploy", "Deploy with care.");
    write_skill(user.path(), "review", "Review the change.");
    // 正文为空，加载时被跳过。
    write_skill(user.path(), "broken", "   ");
    let (_runtime, _directory, registry) = mount(user.path()).await;

    let result = registry
        .dispatch_line("/reload skills", &context())
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Text(
            "已重载 1 个类型（作用域：all），其中 1 个类型有失败。\n\
             - skills：成功 2，失败 1\n  \
             - broken could not be loaded: missing_frontmatter"
                .to_owned()
        )
    );

    // 不带类型时按固定顺序依次派发全部类型。这里只挂载了技能插件，其余
    // 五个类型没有订阅者，如实记为失败。
    let SlashCommandResult::Text(text) =
        registry.dispatch_line("/reload", &context()).await.unwrap()
    else {
        panic!("/reload answers with text");
    };
    let positions: Vec<usize> = ReloadType::ALL
        .iter()
        .map(|target| {
            text.find(&format!("\n- {}：", target.as_str()))
                .expect("every type is listed")
        })
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
    assert!(
        text.starts_with("已重载 6 个类型（作用域：all），其中 6 个类型有失败。"),
        "{text}"
    );
    assert!(
        text.contains(
            "\n- skills：成功 2，失败 1\n  - broken could not be loaded: missing_frontmatter"
        ),
        "{text}"
    );
    for unavailable in ["commands", "agents", "extensions", "mcp", "plugins"] {
        assert!(
            text.contains(&format!(
                "\n- {unavailable}：成功 0，失败 1\n  - reload participant unavailable: {unavailable}"
            )),
            "{text}"
        );
    }
}

#[tokio::test]
async fn invalid_arguments_are_reported_as_an_invalid_argument() {
    let user = TempDir::new().unwrap();
    let (_runtime, _directory, registry) = mount(user.path()).await;
    let error = registry
        .dispatch_line("/reload bogus", &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, SlashCommandError::InvalidArgument(name, reason) if name == "reload" && reason.contains("unknown argument \"bogus\"")),
        "{error}"
    );
}
