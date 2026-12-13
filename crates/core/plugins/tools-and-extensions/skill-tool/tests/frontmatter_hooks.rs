//! 技能和命令的文件头里的钩子：资产在某个会话里被加载时，钩子登记到这个会话上。
//!
//! 三条加载路径都覆盖：用户用 `/名称` 调用技能、用户用 `/名称` 调用命令、模型通过
//! Skill 工具加载技能。登记由真实的钩子插件完成，测试用钩子模块的接口查看登记
//! 结果，并触发一次钩子事件确认它确实生效。

use codeagent_plugin_command_management::{CommandConfig, CommandPlugin};
use codeagent_plugin_hook_management::{CodeAgentHooksConfig, CodeAgentHooksPlugin};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use codeagent_plugin_skill_tool::{SkillTool, Sources};
use codeagent_plugin_slash_command::SlashCommandPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility};
use core_contracts::CancellationToken;
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::*;
use serde_json::{Value, json};
use skill_command_contracts::{
    SkillCatalogService, SlashCommandContext, SlashCommandRegistryService, SlashCommandResult,
};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tempfile::TempDir;
use tokio::runtime::Handle;

const HOOKS: &str = "hooks:\n  PreToolUse:\n    - matcher: Bash\n      hooks:\n        - type: command\n          command: echo checked\n";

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

fn write_skill(root: &Path, name: &str, frontmatter: &str) {
    let directory = root.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} description\n{frontmatter}---\nUse {name} with care.\n"),
    )
    .unwrap();
}

fn write_command(root: &Path, name: &str, frontmatter: &str) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join(format!("{name}.md")),
        format!("---\ndescription: {name} description\n{frontmatter}---\nRun {name}.\n"),
    )
    .unwrap();
}

/// 钩子模块运行钩子时需要的宿主。测试只关心钩子有没有被执行。
#[derive(Default)]
struct Host {
    executions: AtomicUsize,
}

impl HookHost for Host {
    // The hook engine asks whether the workspace is trusted before it runs hooks.
    fn workspace_trusted<'a>(&'a self, _: &'a ExecuteCodeAgentHookRequest) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        Box::pin(async {
            Ok(HookGrants {
                allow: true,
                rewrite: true,
                context: true,
                environment: true,
            })
        })
    }

    fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async move {
            self.executions.fetch_add(1, Ordering::SeqCst);
            Ok(HookRawOutput {
                exit_code: 0,
                stdout: "{}".to_owned(),
                stderr: String::new(),
                environment_script: None,
            })
        })
    }

    fn deliver<'a>(
        &'a self,
        _: &'a ExecuteCodeAgentHookRequest,
        _: HookResult,
    ) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct Mounted {
    runtime: Runtime,
    skills: Arc<SkillCatalogService>,
    slash: Arc<SlashCommandRegistryService>,
    hooks: Arc<CodeAgentHooksService>,
    host: Arc<Host>,
    cwd: PathBuf,
    // The directories must outlive the test: dropping them deletes the files.
    _skills: TempDir,
    _commands: TempDir,
    _project: TempDir,
}

/// 挂载钩子插件、斜杠命令注册表、技能插件和命令插件，并放入一个带钩子的
/// 技能、一个不带钩子的技能和一个带钩子的命令。
async fn mount() -> Mounted {
    isolate_usage_dir();
    let skills = TempDir::new().unwrap();
    let commands = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    write_skill(skills.path(), "guarded", HOOKS);
    write_skill(skills.path(), "plain", "");
    write_command(commands.path(), "guarded-run", HOOKS);
    let cwd = skills.path().to_path_buf();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let host = Arc::new(Host::default());
    context
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig {
                report_sink: None,
                host: host.clone(),
                registrations: Vec::new(),
                disable_all_hooks: false,
            },
        )
        .await
        .unwrap();
    context
        .spawn(PreparedPlugin::prepare(SlashCommandPlugin, ()).unwrap())
        .await
        .unwrap();
    context
        .spawn(
            PreparedPlugin::prepare(SkillPlugin, SkillConfig::new(skills.path(), project.path()))
                .unwrap(),
        )
        .await
        .unwrap();
    context
        .spawn(
            PreparedPlugin::prepare(
                CommandPlugin,
                CommandConfig::new(commands.path(), project.path()),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let hooks = context
        .reflect()
        .get::<CodeAgentHooksService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap_or_else(|| panic!("the hook plugin did not publish its service"));
    Mounted {
        skills: context
            .reflect()
            .get::<SkillCatalogService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap_or_else(|| panic!("the skill plugin did not publish its service")),
        slash: context
            .reflect()
            .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
            .unwrap()
            .unwrap_or_else(|| panic!("the slash command plugin did not publish its service")),
        runtime,
        hooks,
        host,
        cwd,
        _skills: skills,
        _commands: commands,
        _project: project,
    }
}

fn slash_context(session: &'static str) -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some(session),
        cancellation: CancellationToken::default(),
    }
}

/// 一个会话里由文件头登记的钩子：来源编号到事件名的列表。
fn frontmatter_hooks_of(mounted: &Mounted, session: &str) -> Vec<(String, String)> {
    let mut listed: Vec<(String, String)> = mounted
        .hooks
        .0
        .list(&mounted.cwd, session)
        .unwrap()
        .into_iter()
        .filter(|hook| hook.source == HookSourceKind::Frontmatter)
        .map(|hook| (hook.origin_id.clone(), hook.event.clone()))
        .collect();
    listed.sort();
    listed
}

/// 像 session-management 一样触发一次 `PreToolUse`。
async fn use_tool(mounted: &Mounted, session: &str, tool: &str) {
    mounted
        .hooks
        .0
        .execute(ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: "PreToolUse".to_owned(),
            cwd: mounted.cwd.clone(),
            session_id: session.to_owned(),
            input: json!({ "tool_name": tool, "tool_input": { "command": "ls" } }),
            managed: false,
            decision_only: false,
            budget: Duration::from_secs(3),
            non_interactive: false,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_skill_loaded_by_the_user_registers_its_hooks_on_that_session() {
    let mounted = mount().await;
    assert!(frontmatter_hooks_of(&mounted, "one").is_empty());

    let result = mounted
        .slash
        .dispatch_line("/guarded", &slash_context("one"))
        .await
        .unwrap();
    assert_eq!(
        result,
        SlashCommandResult::Submit("Use guarded with care.".to_owned())
    );
    let listed = frontmatter_hooks_of(&mounted, "one");
    assert_eq!(
        listed,
        [("skill:guarded".to_owned(), "PreToolUse".to_owned())]
    );
    let hook = mounted
        .hooks
        .0
        .list(&mounted.cwd, "one")
        .unwrap()
        .into_iter()
        .find(|hook| hook.origin_id == "skill:guarded")
        .unwrap();
    assert_eq!(hook.matcher.as_deref(), Some("Bash"));
    assert_eq!(hook.handler_type, "command");
    assert!(hook.enabled);

    // The hook runs for a matching tool call in that session.
    use_tool(&mounted, "one", "Bash").await;
    assert_eq!(mounted.host.executions.load(Ordering::SeqCst), 1);
    // Another session did not load the skill, so it has no such hook.
    use_tool(&mounted, "two", "Bash").await;
    assert_eq!(mounted.host.executions.load(Ordering::SeqCst), 1);

    // Loading the same skill again does not register the hooks a second time.
    mounted
        .slash
        .dispatch_line("/guarded", &slash_context("one"))
        .await
        .unwrap();
    assert_eq!(
        frontmatter_hooks_of(&mounted, "one"),
        [("skill:guarded".to_owned(), "PreToolUse".to_owned())]
    );
    // A skill without hooks registers nothing.
    mounted
        .slash
        .dispatch_line("/plain", &slash_context("one"))
        .await
        .unwrap();
    assert_eq!(frontmatter_hooks_of(&mounted, "one").len(), 1);
    drop(mounted.runtime);
}

#[tokio::test]
async fn each_session_registers_the_hooks_it_loads() {
    let mounted = mount().await;
    for session in ["one", "two"] {
        mounted
            .slash
            .dispatch_line("/guarded", &slash_context(session))
            .await
            .unwrap();
    }
    assert_eq!(frontmatter_hooks_of(&mounted, "one").len(), 1);
    assert_eq!(frontmatter_hooks_of(&mounted, "two").len(), 1);
    assert!(frontmatter_hooks_of(&mounted, "three").is_empty());
    drop(mounted.runtime);
}

#[tokio::test]
async fn a_command_loaded_by_the_user_registers_its_hooks_too() {
    let mounted = mount().await;
    mounted
        .slash
        .dispatch_line("/guarded-run", &slash_context("one"))
        .await
        .unwrap();
    assert_eq!(
        frontmatter_hooks_of(&mounted, "one"),
        [("command:guarded-run".to_owned(), "PreToolUse".to_owned())]
    );
    use_tool(&mounted, "one", "Bash").await;
    assert_eq!(mounted.host.executions.load(Ordering::SeqCst), 1);
    drop(mounted.runtime);
}

#[tokio::test]
async fn loading_without_a_session_registers_nothing() {
    let mounted = mount().await;
    // Reading a skill for any other reason than using it in a session: the HTTP
    // detail route and the listing do that.
    mounted
        .skills
        .load_for("guarded", skill_command_contracts::Caller::User, None)
        .unwrap();
    assert!(frontmatter_hooks_of(&mounted, "one").is_empty());
    // A slash command without a session id cannot register hooks either.
    mounted
        .slash
        .dispatch_line(
            "/guarded",
            &SlashCommandContext {
                directory: None,
                session_id: None,
                cancellation: CancellationToken::default(),
            },
        )
        .await
        .unwrap();
    assert!(frontmatter_hooks_of(&mounted, "one").is_empty());
    drop(mounted.runtime);
}

#[tokio::test]
async fn a_skill_loaded_by_the_model_registers_its_hooks_on_the_calling_session() {
    let mounted = mount().await;
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.as_ref().clone()),
        commands: None,
        registry: None,
    });
    let body = tool
        .execute(&json!({ "name": "guarded" }), Some("model-session"))
        .unwrap();
    assert_eq!(body, "Use guarded with care.");
    assert_eq!(
        frontmatter_hooks_of(&mounted, "model-session"),
        [("skill:guarded".to_owned(), "PreToolUse".to_owned())]
    );
    use_tool(&mounted, "model-session", "Bash").await;
    assert_eq!(mounted.host.executions.load(Ordering::SeqCst), 1);
    drop(mounted.runtime);
}
