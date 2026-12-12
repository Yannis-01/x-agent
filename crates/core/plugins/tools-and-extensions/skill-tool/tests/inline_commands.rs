//! 技能和命令正文里的内联命令：用户用斜杠命令调用、模型通过 Skill 工具加载，
//! 两条路径都会在提交正文之前执行其中的命令；配置项关闭时拒绝加载。

use codeagent_plugin_command_management::{CommandConfig, CommandPlugin};
use codeagent_plugin_skill_management::{SkillConfig, SkillPlugin};
use codeagent_plugin_skill_tool::{SkillTool, Sources};
use codeagent_plugin_slash_command::SlashCommandPlugin;
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, ServiceVisibility,
};
use core_contracts::CancellationToken;
use shell_contracts::{
    ShellExecution, ShellExecutor, ShellExecutorService, ShellFuture, ShellKind, ShellOutcome,
    ShellRequest,
};
use skill_command_contracts::{
    INLINE_SHELL_SETTING, InlineShell, SkillCatalogService, SlashCommandContext, SlashCommandError,
    SlashCommandRegistryService, SlashCommandResult, enabled, set_enabled,
};
use std::sync::{Arc, Mutex, MutexGuard};
use std::{convert::Infallible, io};
use tempfile::TempDir;
use tokio::runtime::Handle;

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

/// 一个不启动进程的执行服务：记下收到的请求，把 `say hi` 的输出定为 `hi`。
#[derive(Default)]
struct FakeShell {
    requests: Mutex<Vec<(ShellKind, String)>>,
}

impl ShellExecutor for FakeShell {
    fn execute(&self, request: ShellRequest) -> ShellFuture<'_> {
        Box::pin(async move {
            self.requests
                .lock()
                .unwrap()
                .push((request.kind, request.script.clone()));
            Ok(ShellOutcome {
                exit_code: Some(0),
                signal: None,
                stdout: if request.script == "say hi" {
                    "hi\n".to_owned()
                } else {
                    String::new()
                },
                stderr: String::new(),
                truncated: false,
                timed_out: false,
                cancelled: false,
                execution: ShellExecution::Local,
            })
        })
    }
}

/// 把测试用的执行服务发布到运行时。
struct ShellProvider;

impl Plugin for ShellProvider {
    type Config = Arc<FakeShell>;
    type Input = Arc<FakeShell>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.inline-shell.executor"
    }

    fn prepare(&self, shell: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(shell)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, shell: &Self::Input) -> Result<(), io::Error> {
        let shared: Arc<dyn ShellExecutor> = shell.clone();
        context
            .provide(Arc::new(ShellExecutorService::from_shared(shared)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 把配置开关设成给定的值，离开作用域时恢复原来的值。开关是整个进程共用的。
struct Switched {
    previous: bool,
    _lock: MutexGuard<'static, ()>,
}

fn switch(value: bool) -> Switched {
    static LOCK: Mutex<()> = Mutex::new(());
    let lock = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let previous = enabled();
    set_enabled(value);
    Switched {
        previous,
        _lock: lock,
    }
}

impl Drop for Switched {
    fn drop(&mut self) {
        set_enabled(self.previous);
    }
}

struct Mounted {
    runtime: Runtime,
    shell: Arc<FakeShell>,
    slash: Arc<SlashCommandRegistryService>,
    skills: Arc<SkillCatalogService>,
    // The directories must outlive the test: dropping them deletes the files.
    _directories: (TempDir, TempDir, TempDir),
}

/// 三个技能和一个命令：正文里带一条 bash 命令、带一条 PowerShell 命令、不带命令。
async fn mount() -> Mounted {
    isolate_usage_dir();
    let skills = TempDir::new().unwrap();
    let commands = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let skill = |name: &str, frontmatter: &str| {
        std::fs::create_dir_all(skills.path().join(name)).unwrap();
        std::fs::write(
            skills.path().join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} description\n{frontmatter}---\nValue: !`say hi`\n"),
        )
        .unwrap();
    };
    skill("ticker", "");
    skill("ticker-ps", "shell: powershell\n");
    std::fs::create_dir_all(skills.path().join("plain")).unwrap();
    std::fs::write(
        skills.path().join("plain").join("SKILL.md"),
        "---\nname: plain\ndescription: plain description\n---\nJust text with `code`.\n",
    )
    .unwrap();
    std::fs::write(
        commands.path().join("ticker-run.md"),
        "---\ndescription: ticker-run description\n---\nValue: !`say hi`\n",
    )
    .unwrap();

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let shell = Arc::new(FakeShell::default());
    context
        .spawn(PreparedPlugin::prepare(ShellProvider, Arc::clone(&shell)).unwrap())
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
    let missing = "a plugin did not publish its service";
    let slash = context
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap_or_else(|| panic!("the slash command plugin did not publish its service"));
    let skill_catalog = context
        .reflect()
        .get::<SkillCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap_or_else(|| panic!("{missing}"));
    // The slash commands of the files are registered by a poll that runs every
    // second; wait until they are there.
    for _ in 0..200 {
        let listed = slash.list();
        if ["ticker", "ticker-ps", "plain", "ticker-run"]
            .iter()
            .all(|name| listed.iter().any(|command| command.name == *name))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    Mounted {
        runtime,
        shell,
        slash,
        skills: skill_catalog,
        _directories: (skills, commands, project),
    }
}

fn slash() -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

async fn run(
    mounted: &Mounted,
    line: &'static str,
) -> Result<SlashCommandResult, SlashCommandError> {
    mounted.slash.dispatch_line(line, &slash()).await
}

#[tokio::test]
async fn inline_commands_are_refused_while_the_setting_is_off() {
    let _switch = switch(false);
    let mounted = mount().await;
    let error = run(&mounted, "/ticker").await.unwrap_err();
    assert!(
        matches!(&error, SlashCommandError::Failed(name, detail)
            if name == "ticker" && detail.contains(INLINE_SHELL_SETTING) && detail.contains("disabled")),
        "{error:?}"
    );
    assert!(
        mounted.shell.requests.lock().unwrap().is_empty(),
        "nothing is run while the setting is off"
    );
    // A body without inline commands is submitted as usual.
    assert_eq!(
        run(&mounted, "/plain").await.unwrap(),
        SlashCommandResult::Submit("Just text with `code`.".to_owned())
    );
    drop(mounted.runtime);
}

#[tokio::test]
async fn inline_commands_run_before_the_body_is_submitted() {
    let _switch = switch(true);
    let mounted = mount().await;
    assert_eq!(
        run(&mounted, "/ticker").await.unwrap(),
        SlashCommandResult::Submit("Value: hi".to_owned())
    );
    // The `shell` field of the frontmatter selects the shell.
    assert_eq!(
        run(&mounted, "/ticker-ps").await.unwrap(),
        SlashCommandResult::Submit("Value: hi".to_owned())
    );
    // Commands support inline commands in the same way.
    assert_eq!(
        run(&mounted, "/ticker-run").await.unwrap(),
        SlashCommandResult::Submit("Value: hi".to_owned())
    );
    let requests = mounted.shell.requests.lock().unwrap().clone();
    assert_eq!(
        requests,
        [
            (ShellKind::Bash, "say hi".to_owned()),
            (ShellKind::PowerShell, "say hi".to_owned()),
            (ShellKind::Bash, "say hi".to_owned()),
        ]
    );
    drop(mounted.runtime);
}

#[tokio::test]
async fn a_skill_loaded_by_the_model_runs_its_inline_commands() {
    let _switch = switch(true);
    let mounted = mount().await;
    let shared: Arc<dyn ShellExecutor> = Arc::clone(&mounted.shell) as _;
    let lookup =
        Arc::new(move || Some(Arc::new(ShellExecutorService::from_shared(shared.clone()))));
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.as_ref().clone()),
        commands: None,
        registry: None,
    })
    .with_inline(InlineShell::new(lookup));
    let loaded = tool
        .load(
            &serde_json::json!({ "name": "ticker" }),
            Some("model-session"),
        )
        .unwrap();
    assert_eq!(loaded.content, "Value: !`say hi`");
    assert_eq!(
        loaded.directory,
        mounted._directories.0.path().join("ticker").to_path_buf()
    );
    let body = tool.expand(loaded, Some("model-session")).await.unwrap();
    assert_eq!(body, "Value: hi");
    // Loading alone runs nothing; the executor of the tool runs the commands.
    let loaded = tool
        .load(&serde_json::json!({ "name": "plain" }), None)
        .unwrap();
    assert_eq!(
        tool.expand(loaded, None).await.unwrap(),
        "Just text with `code`."
    );
    assert_eq!(
        mounted.shell.requests.lock().unwrap().len(),
        1,
        "only the body with a command ran something"
    );
    drop(mounted.runtime);
}

#[tokio::test]
async fn without_a_shell_service_the_body_is_not_submitted() {
    let _switch = switch(true);
    let mounted = mount().await;
    // Hide the shell service behind a lookup that finds nothing.
    let tool = SkillTool::new(Sources {
        skills: Some(mounted.skills.as_ref().clone()),
        commands: None,
        registry: None,
    })
    .with_inline(InlineShell::new(Arc::new(|| None)));
    let loaded = tool
        .load(&serde_json::json!({ "name": "ticker" }), None)
        .unwrap();
    let error = tool.expand(loaded, None).await.unwrap_err();
    assert!(error.to_string().contains("shell execution service"));
    drop(mounted.runtime);
}
