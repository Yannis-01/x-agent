//! 命令定义的钩子：命令目录怎样应用钩子的修改，以及命令插件何时收集它。
//!
//! 监听方只能在插件激活时注册，所以测试用一个插件来挂它，见 [`HookListeners`]。

use codeagent_plugin_command_management::{CommandCatalog, CommandConfig, CommandPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{
    CallbackError, DispatchMode, EventRouting, InjectSpec, Listener, Plugin, PluginRunContext,
    PreparedPlugin, Runtime, ServiceVisibility,
};
use core_contracts::CancellationToken;
use core_runtime_services::server_lifecycle::{ReloadRequested, ReloadScope, ReloadType};
use skill_command_contracts::{
    Caller, CommandCatalogService, CommandDefinitionsArgs, CommandDefinitionsHook, ExtensionError,
    ExtensionScope, HookCommand, PluginScope, SlashCommandContext, SlashCommandRegistryService,
    SlashCommandResult,
};
use std::{convert::Infallible, fs, io, path::Path, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// 技能使用记录写进用户主目录下的全局状态文件。测试把主目录指向一个临时
/// 目录，不改动真实的文件。
fn isolate_usage_dir() {
    static DIRECTORY: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    let directory = DIRECTORY.get_or_init(|| tempfile::tempdir().unwrap());
    // SAFETY: these tests all set the same value.
    unsafe {
        std::env::set_var("USERPROFILE", directory.path());
        std::env::set_var("HOME", directory.path());
    }
}

fn write_command(root: &Path, name: &str, body: &str) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join(format!("{name}.md")),
        format!("---\ndescription: {name} description\n---\n{body}\n"),
    )
    .unwrap();
}

fn kept(name: &str, description: &str) -> HookCommand {
    HookCommand {
        name: name.to_owned(),
        description: description.to_owned(),
        prompt: String::new(),
    }
}

fn added(name: &str, description: &str, prompt: &str) -> HookCommand {
    HookCommand {
        name: name.to_owned(),
        description: description.to_owned(),
        prompt: prompt.to_owned(),
    }
}

fn names(catalog: &CommandCatalogService) -> Vec<String> {
    catalog
        .list()
        .unwrap()
        .into_iter()
        .map(|command| command.name)
        .collect()
}

/// 一个带两个命令文件的用户级目录。
fn two_commands() -> (TempDir, Arc<CommandCatalog>, CommandCatalogService) {
    let user = TempDir::new().unwrap();
    write_command(user.path(), "build", "Run the build.");
    write_command(user.path(), "deploy", "Deploy it.");
    let catalog =
        Arc::new(CommandCatalog::load(&CommandConfig::new(user.path(), user.path())).unwrap());
    let service = CommandCatalogService::from_shared(catalog.clone());
    (user, catalog, service)
}

#[test]
fn the_hook_changes_a_description_removes_a_command_and_adds_commands() {
    let (user, catalog, service) = two_commands();
    // The hook is given every command with its body, in name order.
    let current = catalog.current_commands().unwrap();
    assert_eq!(
        current,
        [
            added("build", "build description", "Run the build."),
            added("deploy", "deploy description", "Deploy it."),
        ]
    );

    catalog
        .apply_hook_definitions(&[
            kept("build", "Build the project"),
            added("/greet", "Greet someone", "Hello $ARGUMENTS"),
            added("ship", "", "Ship the project."),
        ])
        .unwrap();

    assert_eq!(names(&service), ["build", "greet", "ship"]);
    // The description of an existing command changes; its body does not.
    assert_eq!(
        service.get("build").unwrap().summary.description,
        "Build the project"
    );
    assert_eq!(service.load("build").unwrap(), "Run the build.");
    // A removed command cannot be found or loaded ...
    assert!(matches!(
        service.get("deploy"),
        Err(ExtensionError::NotFound(_))
    ));
    assert!(service.load_for("deploy", Caller::User, None).is_err());
    // ... and it cannot be deleted either, so the file behind it stays.
    assert!(matches!(
        service.remove_at("deploy", None, None),
        Err(ExtensionError::NotFound(_))
    ));
    assert!(user.path().join("deploy.md").exists());
    // An added command is loaded for both the user and the model. Without a
    // description, the first line of its body is used.
    let greet = service.load_for("greet", Caller::Model, None).unwrap();
    assert_eq!(greet.content, "Hello $ARGUMENTS");
    assert_eq!(greet.summary.description, "Greet someone");
    assert_eq!(
        greet.summary.scope,
        ExtensionScope::Plugin(PluginScope::Local)
    );
    assert_eq!(greet.summary.path, "hook:greet");
    assert_eq!(
        service.get("ship").unwrap().summary.description,
        "Ship the project."
    );
    // An added command has no file, so it cannot be deleted.
    assert!(service.remove_at("greet", None, None).is_err());
}

/// 问题 #79：带正文的清单（`definitions_at`）与摘要清单走同一套规则——名称和
/// 顺序相同，钩子对描述、删除和新增的修改同样生效，并且每一项都带着正文。
#[test]
fn the_listing_with_bodies_follows_the_same_rules_as_the_summary_listing() {
    let (_user, catalog, service) = two_commands();
    catalog
        .apply_hook_definitions(&[
            kept("build", "Build the project"),
            added("/greet", "Greet someone", "Hello $ARGUMENTS"),
            added("ship", "", "Ship the project."),
        ])
        .unwrap();

    let summaries = service.list().unwrap();
    let definitions = service.definitions_at(None).unwrap();
    let summary_names: Vec<&str> = summaries
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    let definition_names: Vec<&str> = definitions
        .iter()
        .map(|command| command.summary.name.as_str())
        .collect();
    assert_eq!(definition_names, ["build", "greet", "ship"]);
    assert_eq!(definition_names, summary_names);

    // An existing command keeps its body and takes the changed description.
    let build = definitions
        .iter()
        .find(|command| command.summary.name == "build")
        .unwrap();
    assert_eq!(build.summary.description, "Build the project");
    assert_eq!(build.content, "Run the build.");
    // A command the hook removed is not listed with a body either.
    assert!(
        definitions
            .iter()
            .all(|command| command.summary.name != "deploy")
    );
    // A command the hook added carries the body the hook gave.
    let greet = definitions
        .iter()
        .find(|command| command.summary.name == "greet")
        .unwrap();
    assert_eq!(greet.content, "Hello $ARGUMENTS");
    assert_eq!(greet.summary.path, "hook:greet");
}

#[test]
fn an_added_command_never_replaces_a_command_that_exists() {
    let (_user, catalog, service) = two_commands();
    catalog
        .apply_hook_definitions(&[added("/build", "Another description", "Another body.")])
        .unwrap();
    assert_eq!(names(&service), ["build"]);
    // The existing command keeps its description and its body.
    let build = service.get("build").unwrap();
    assert_eq!(build.summary.description, "Another description");
    assert_eq!(build.content, "Run the build.");
}

#[test]
fn entries_that_cannot_be_commands_are_not_added() {
    let (_user, catalog, service) = two_commands();
    catalog
        .apply_hook_definitions(&[
            kept("build", "build description"),
            kept("deploy", "deploy description"),
            added("my command", "Has a space in its name", "Hello."),
            added("/greet", "Has no body", "  "),
        ])
        .unwrap();
    assert_eq!(names(&service), ["build", "deploy"]);
}

#[test]
fn the_hook_is_given_the_commands_before_its_own_changes() {
    let (_user, catalog, service) = two_commands();
    catalog
        .apply_hook_definitions(&[kept("build", "Changed"), added("greet", "Greet", "Hello.")])
        .unwrap();
    assert_eq!(names(&service), ["build", "greet"]);
    // The list given to the hook on the next collection is still the original
    // one, so changes do not pile up from one collection to the next.
    assert_eq!(
        catalog.current_commands().unwrap(),
        [
            added("build", "build description", "Run the build."),
            added("deploy", "deploy description", "Deploy it."),
        ]
    );
}

#[test]
fn the_changes_follow_the_command_files() {
    let (user, catalog, service) = two_commands();
    catalog
        .apply_hook_definitions(&[kept("build", "Changed"), added("greet", "Greet", "Hello.")])
        .unwrap();
    // `deploy` was removed by the hook. A new file is not touched by the hook
    // and shows up as usual.
    write_command(user.path(), "lint", "Lint the code.");
    assert_eq!(names(&service), ["build", "greet", "lint"]);
    // A removed command stays removed when its file is rewritten, and a changed
    // description keeps applying when its file is rewritten.
    fs::write(user.path().join("deploy.md"), "---\n---\nDeploy again.\n").unwrap();
    fs::write(user.path().join("build.md"), "---\n---\nBuild again.\n").unwrap();
    assert_eq!(names(&service), ["build", "greet", "lint"]);
    assert_eq!(
        service.load("build").unwrap(),
        "Build again.",
        "the body comes from the file, the description from the hook"
    );
    // Removing the changes restores the commands from the files.
    catalog.apply_command_edits(Default::default());
    assert_eq!(names(&service), ["build", "deploy", "lint"]);
}

/// 把钩子的监听方注册进运行时。监听方只能在插件激活时注册，所以用一个插件
/// 来挂它。
struct HookListeners(Listener<CommandDefinitionsHook>);

impl Plugin for HookListeners {
    type Config = Listener<CommandDefinitionsHook>;
    type Input = Listener<CommandDefinitionsHook>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.command-definitions.hooks"
    }

    fn prepare(&self, listener: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(listener)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        context.on(input.clone()).map_err(io::Error::other)?;
        Ok(())
    }
}

/// 一个监听方，它在钩子里的行为由 `answer` 决定：返回修改后的清单，或者失败。
fn listener(
    answer: impl Fn(CommandDefinitionsArgs) -> Result<Vec<HookCommand>, CallbackError>
    + Send
    + Sync
    + 'static,
) -> HookListeners {
    let answer = Arc::new(answer);
    HookListeners(Listener::responder(
        move |_, args: CommandDefinitionsArgs| {
            let answer = Arc::clone(&answer);
            async move { Ok(Some(answer(args)?)) }
        },
    ))
}

/// 删除以 `draft` 开头的命令，修改 `build` 的描述，并新增 `greet`。
fn usual_answer(args: CommandDefinitionsArgs) -> Result<Vec<HookCommand>, CallbackError> {
    Ok(args
        .commands
        .into_iter()
        .filter(|command| !command.name.starts_with("draft"))
        .map(|command| {
            if command.name == "build" {
                kept("build", "Build the project")
            } else {
                HookCommand {
                    prompt: String::new(),
                    ..command
                }
            }
        })
        .chain([added("greet", "Greet someone", "Hello $ARGUMENTS")])
        .collect())
}

/// 先挂载斜杠命令注册表和钩子的监听方，再挂载命令插件。
async fn mount(
    user: &Path,
    project: &Path,
    hooks: HookListeners,
) -> (
    Runtime,
    Arc<CommandCatalogService>,
    Arc<SlashCommandRegistryService>,
) {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(
            PreparedPlugin::prepare(codeagent_plugin_slash_command::SlashCommandPlugin, ())
                .unwrap(),
        )
        .await
        .unwrap();
    let hook_config = hooks.0.clone();
    context
        .spawn(PreparedPlugin::prepare(hooks, hook_config).unwrap())
        .await
        .unwrap();
    context
        .spawn(PreparedPlugin::prepare(CommandPlugin, CommandConfig::new(user, project)).unwrap())
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<CommandCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let registry = context
        .reflect()
        .get::<SlashCommandRegistryService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    (runtime, catalog, registry)
}

/// 等待条件成立，最多等五秒；超时返回最后一次的检查结果。
async fn wait_for<T>(mut condition: impl FnMut() -> T, met: impl Fn(&T) -> bool) -> T {
    let mut last = condition();
    for _ in 0..200 {
        if met(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        last = condition();
    }
    last
}

/// 像 Bootstrap 一样派发一次命令的重载。
async fn reload(runtime: &Runtime) {
    runtime
        .context()
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ReloadRequested>(
            DispatchMode::Parallel,
            ReloadRequested {
                reload_id: "hook-test".to_owned(),
                scope: ReloadScope::All,
                target: ReloadType::Commands,
                directory: None,
                workspace: None,
            },
        )
        .unwrap()
        .collect()
        .await
        .unwrap();
}

/// 注册表里由命令贡献的斜杠命令，不含内置的 `/reload`。
fn slash_names(registry: &SlashCommandRegistryService) -> Vec<String> {
    let mut names: Vec<String> = registry
        .list()
        .into_iter()
        .filter(|command| {
            command.name != "reload"
                && command.name != codeagent_plugin_slash_command::STATUSLINE_COMMAND_NAME
        })
        .map(|command| command.name)
        .collect();
    names.sort();
    names
}

fn slash_context() -> SlashCommandContext<'static> {
    SlashCommandContext {
        directory: None,
        session_id: Some("session-1"),
        cancellation: CancellationToken::default(),
    }
}

#[tokio::test]
async fn the_hook_runs_when_the_plugin_starts_and_the_slash_commands_follow() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    write_command(user.path(), "build", "Run the build.");
    write_command(user.path(), "draft-notes", "Notes.");
    let (runtime, catalog, registry) =
        mount(user.path(), user.path(), listener(usual_answer)).await;

    // The collection runs in the background after the plugin starts.
    let listed = wait_for(
        || names(&catalog),
        |names| names.contains(&"greet".to_owned()),
    )
    .await;
    assert_eq!(
        listed,
        ["build", "greet"],
        "draft-notes is removed by the hook"
    );
    assert_eq!(
        catalog.get("build").unwrap().summary.description,
        "Build the project"
    );
    // The slash command registry follows within its one-second polling.
    let registered = wait_for(
        || slash_names(&registry),
        |names| names.contains(&"greet".to_owned()),
    )
    .await;
    assert_eq!(registered, ["build", "greet"]);
    let listed = registry
        .list()
        .into_iter()
        .find(|command| command.name == "build")
        .unwrap();
    assert_eq!(listed.description, "Build the project");

    // An added command is invoked like any other command.
    let greeted = registry
        .dispatch_line("/greet Alice", &slash_context())
        .await
        .unwrap();
    assert_eq!(
        greeted,
        SlashCommandResult::Submit("Hello Alice".to_owned())
    );
    // A removed command is no longer a slash command.
    assert!(
        registry
            .dispatch_line("/draft-notes", &slash_context())
            .await
            .is_err()
    );
    drop(runtime);
}

#[tokio::test]
async fn without_a_listener_the_commands_are_left_alone() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    write_command(user.path(), "build", "Run the build.");
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    context
        .spawn(
            PreparedPlugin::prepare(CommandPlugin, CommandConfig::new(user.path(), user.path()))
                .unwrap(),
        )
        .await
        .unwrap();
    let catalog = context
        .reflect()
        .get::<CommandCatalogService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    // Give the background collection time to run before reading.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(names(&catalog), ["build"]);
    assert_eq!(
        catalog.get("build").unwrap().summary.description,
        "build description"
    );
    drop(runtime);
}

#[tokio::test]
async fn a_failing_hook_leaves_the_commands_as_they_are() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    write_command(user.path(), "build", "Run the build.");
    let failing = listener(|_| Err(CallbackError::new("the hook script failed")));
    let (runtime, catalog, _registry) = mount(user.path(), user.path(), failing).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(names(&catalog), ["build"]);
    assert_eq!(
        catalog.get("build").unwrap().summary.description,
        "build description"
    );
    drop(runtime);
}

#[tokio::test]
async fn reloading_the_commands_runs_the_hook_again() {
    isolate_usage_dir();
    let user = TempDir::new().unwrap();
    write_command(user.path(), "build", "Run the build.");
    let (runtime, catalog, registry) =
        mount(user.path(), user.path(), listener(usual_answer)).await;
    let listed = wait_for(
        || names(&catalog),
        |names| names.contains(&"greet".to_owned()),
    )
    .await;
    assert_eq!(listed, ["build", "greet"]);

    // A command file that appears later is handled by the hook at the next
    // reload, without waiting for the polling.
    write_command(user.path(), "draft-plan", "Plan.");
    write_command(user.path(), "lint", "Lint the code.");
    reload(&runtime).await;
    assert_eq!(names(&catalog), ["build", "greet", "lint"]);
    assert_eq!(slash_names(&registry), ["build", "greet", "lint"]);
    drop(runtime);
}
