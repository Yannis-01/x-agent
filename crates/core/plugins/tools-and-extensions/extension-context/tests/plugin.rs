//! 扩展上下文插件的生命周期：挂载后，真实的系统提示词里出现技能与命令目录。
//!
//! 与 skill-management / command-management 的测试不同，这里把提示词服务、
//! 两个目录和本插件一起挂进同一个运行时，再通过 `ContextPromptApi` 组装一次
//! 提示词——验证的是端到端联调，而不是本插件自己的渲染函数。

use codeagent_plugin_command_management::{CommandCatalog, CommandConfig, CommandPlugin};
use codeagent_plugin_extension_context::{ExtensionContextPlugin, SECTION_NAME};
use codeagent_plugin_session_management::plugin::codeagent::context_prompt::ContextPromptPlugin;
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use context_management_contracts::context::context_prompt::ContextPromptApi;
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::pending_deps::{ModelId, ToolsContext};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Context, Runtime, ServiceVisibility};
use core_contracts::SessionId;
use std::path::Path;

fn write_skill(root: &Path, name: &str, description: &str) {
    std::fs::create_dir_all(root.join(name)).unwrap();
    std::fs::write(
        root.join(name).join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nBody.\n"),
    )
    .unwrap();
}

fn write_command(root: &Path, relative: &str, description: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!("---\ndescription: {description}\n---\nBody.\n"),
    )
    .unwrap();
}

struct Fixture {
    _skills: tempfile::TempDir,
    _commands: tempfile::TempDir,
    _project: tempfile::TempDir,
    runtime: Runtime,
    prompt: std::sync::Arc<ContextPromptService>,
}

async fn fixture(with_commands: bool) -> Fixture {
    let skills = tempfile::TempDir::new().unwrap();
    let commands = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    write_skill(skills.path(), "safe-edit", "Edit with care");
    write_skill(skills.path(), "review", "Review a change");
    if with_commands {
        write_command(commands.path(), "deploy.md", "Ship the workspace");
        write_command(commands.path(), "team/fix.md", "Fix an issue");
    }

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    root.plugin(SkillPlugin, SkillConfig::new(skills.path(), project.path()))
        .await
        .unwrap();
    root.plugin(
        CommandPlugin,
        CommandConfig::new(commands.path(), project.path()),
    )
    .await
    .unwrap();
    root.plugin(ExtensionContextPlugin, ()).await.unwrap();
    let prompt = root
        .reflect()
        .get::<ContextPromptService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the prompt service is published");
    Fixture {
        _skills: skills,
        _commands: commands,
        _project: project,
        runtime,
        prompt,
    }
}

fn session_id() -> SessionId {
    SessionId::from("extension-context-test")
}

fn opts() -> context_management_contracts::context::context_prompt::PromptOpts {
    context_management_contracts::context::context_prompt::PromptOpts {
        tools: ToolsContext::default(),
        model: ModelId("test-model".into()),
        additional_working_directories: Vec::new(),
        mcp_clients: Vec::new(),
        cwd: None,
    }
}

async fn system_prompt(prompt: &ContextPromptService) -> String {
    let session = session_id();
    prompt
        .api
        .get_system_prompt(&session, opts())
        .await
        .unwrap()
        .join("\n")
}

#[tokio::test]
async fn the_system_prompt_lists_skills_and_commands() {
    let f = fixture(true).await;
    let text = system_prompt(&f.prompt).await;
    assert!(text.contains("可用扩展"), "section missing from:\n{text}");
    assert!(text.contains("`/safe-edit`: Edit with care"), "{text}");
    assert!(text.contains("`/review`: Review a change"), "{text}");
    assert!(text.contains("`/deploy`: Ship the workspace"), "{text}");
    assert!(text.contains("`/team:fix`: Fix an issue"), "{text}");
    // Entries are sorted by name so the prompt is stable across runs.
    let safe = text.find("`/safe-edit`").unwrap();
    let review = text.find("`/review`").unwrap();
    assert!(review < safe, "review must sort before safe-edit:\n{text}");
}

#[tokio::test]
async fn without_a_command_catalogue_only_skills_are_listed() {
    let f = fixture_with_skills_only().await;
    let text = system_prompt(&f.prompt).await;
    assert!(text.contains("`/safe-edit`"), "{text}");
    assert!(
        !text.contains("可用扩展") || !text.contains("team:fix"),
        "{text}"
    );
}

async fn fixture_with_skills_only() -> Fixture {
    let skills = tempfile::TempDir::new().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    write_skill(skills.path(), "safe-edit", "Edit with care");

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.plugin(ContextPromptPlugin, ()).await.unwrap();
    root.plugin(SkillPlugin, SkillConfig::new(skills.path(), project.path()))
        .await
        .unwrap();
    root.plugin(ExtensionContextPlugin, ()).await.unwrap();
    let prompt = root
        .reflect()
        .get::<ContextPromptService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the prompt service is published");
    Fixture {
        _skills: skills,
        _commands: tempfile::TempDir::new().unwrap(),
        _project: project,
        runtime,
        prompt,
    }
}

#[tokio::test]
async fn a_disabled_skill_leaves_the_prompt_on_the_next_turn() {
    let f = fixture(true).await;
    assert!(system_prompt(&f.prompt).await.contains("/safe-edit"));

    let skills = f
        .runtime
        .context()
        .reflect()
        .get::<skill_command_contracts::SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .expect("the skill catalogue is published");
    skills.set_enabled("safe-edit", false).unwrap();

    // The section is volatile (cache_break: true) and ContextPrompt recomputes
    // volatile sections once per turn. Within the current turn the assembled
    // prompt is stable by design; no remount or re-registration is involved.
    // Advancing to the next turn (invalidate_sections is the public way to
    // drop a session's segment caches) picks up the new catalogue state.
    f.prompt
        .api
        .invalidate_sections(&session_id())
        .expect("invalidate the session caches");
    let text = system_prompt(&f.prompt).await;
    assert!(!text.contains("/safe-edit"), "{text}");
    assert!(text.contains("/review"), "{text}");
}

#[tokio::test]
async fn the_section_is_registered_exactly_once() {
    let f = fixture(true).await;
    let text = system_prompt(&f.prompt).await;
    // ContextPrompt does not deduplicate section names, so this proves both
    // that our section is live and that mounting the plugin registered one
    // section rather than one per catalogue.
    assert_eq!(
        text.matches("可用扩展").count(),
        1,
        "exactly one extension section expected:\n{text}"
    );
    assert_eq!(SECTION_NAME, "available_extensions");
    // Our section sorts after the built-in preamble (priority 0) and
    // environment info (priority 100).
    let env = text.find("Working directory").unwrap();
    let ours = text.find("可用扩展").unwrap();
    assert!(
        env < ours,
        "extension section must follow the environment info:\n{text}"
    );
}
