//! Connect Core's process arguments and shutdown to the configured CLI plugins.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, CmdlineArgs, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_agent_commands::{
    AgentBackend, AgentCommandGroupPlugin, AgentHostPlugin, AgentLease, AgentOpen, AgentService,
    PLUGIN_ID as AGENT_PLUGIN_ID,
};
use codeagent_plugin_cli_command_commands::{
    CommandBackend, CommandCommandGroupPlugin, CommandHostPlugin, CommandLease, CommandOpen,
    CommandService, PLUGIN_ID as COMMAND_PLUGIN_ID,
};
use codeagent_plugin_cli_flag_commands::{
    FlagCommandGroupPlugin, FlagGroupConfig, HealthCheckBackend, HealthCheckHostPlugin,
    HealthCheckRun, PLUGIN_ID, PUBLIC_COMMAND_IDS,
};
use codeagent_plugin_cli_headless_commands::{
    HeadlessBackend, HeadlessCommandGroupPlugin, HeadlessHostPlugin, HeadlessRequest, HeadlessRun,
    HeadlessService, PLUGIN_ID as HEADLESS_PLUGIN_ID,
};
use codeagent_plugin_cli_mcp_commands::{
    McpBackend, McpCommandGroupPlugin, McpHostPlugin, McpLease, McpOpen, McpService,
    PLUGIN_ID as MCP_PLUGIN_ID,
};
use codeagent_plugin_cli_model_commands::{
    ModelBackend, ModelCommandGroupPlugin, ModelHost as ModelMount, ModelHostPlugin, ModelLease,
    ModelList, ModelOpen, ModelProvider, ModelService, PLUGIN_ID as MODEL_PLUGIN_ID,
};
use codeagent_plugin_cli_plugin_commands::{
    PLUGIN_ID as PLUGIN_COMMANDS_PLUGIN_ID, PackageCheck, PluginCheckBackend,
    PluginCheckHostPlugin, PluginCheckRun, PluginCheckService,
    PluginCommandGroupPlugin as PluginCommands, PluginManagementBackend, PluginManagementHost,
    PluginManagementHostPlugin, PluginManagementLease, PluginManagementOpen,
};
use codeagent_plugin_cli_serve_commands::{
    PLUGIN_ID as SERVE_PLUGIN_ID, ServeCommandGroupPlugin, ServerLaunch, ServerLaunchBackend,
    ServerLaunchPlugin, ServerLaunchService, ServerRun,
};
use codeagent_plugin_cli_session_commands::{
    PLUGIN_ID as SESSION_PLUGIN_ID, SessionBackend, SessionCommandGroupPlugin, SessionDelete,
    SessionEntry, SessionHost as SessionMount, SessionHostPlugin, SessionLease, SessionList,
    SessionOpen, SessionService,
};
use codeagent_plugin_cli_skill_commands::{
    PLUGIN_ID as SKILL_PLUGIN_ID, SkillBackend, SkillCommandGroupPlugin, SkillHostPlugin,
    SkillLease, SkillOpen, SkillService,
};
use codeagent_plugin_cli_system_commands::{
    GenerateCommandGroupPlugin, PLUGIN_ID as SYSTEM_PLUGIN_ID,
};
use codeagent_plugin_cli_tui_commands::{
    LocalCoreMode, LocalTuiHost, PLUGIN_ID as TUI_PLUGIN_ID, TerminalClient, TuiCommandGroupPlugin,
};
use codeagent_plugin_cli_update_commands::{
    PLUGIN_ID as UPDATE_PLUGIN_ID, UpdateBackend, UpdateCommandGroupPlugin,
    UpdateHost as UpdateMount, UpdateHostPlugin, UpdateLease, UpdateOpen, UpdateOutcome,
    UpdateReport, UpdateRun, UpdateService,
};
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, PluginManagerService,
};
use codeagent_plugin_plugin_management::{PluginConfig, PluginManagementPlugin};
use cordis_rs::{FiberState, Service};
use core_contracts::PluginId;
use plugin_management_contracts::PluginManagementService;

use super::{
    BuildMetadata, CommandOptions, launch_settings::LaunchSettings, platform_login, sdk_serve,
};
use core_bootstrap_runtime::host::{BuiltinRuntime, take_extension, with_extension};
use core_bootstrap_runtime::platform_login::PlatformLoginExtension;

#[path = "command_host/worktree.rs"]
mod worktree;

const INTERRUPT_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/command_host.rs"]
mod tests;

pub(super) async fn run(
    mut args: Vec<OsString>,
    version: &str,
    mut options: CommandOptions,
) -> io::Result<u8> {
    if let Err(code) = prepare_settings(&mut args, &mut options) {
        return Ok(code);
    }
    run_prepared(args, version, options).await
}

pub(super) fn run_from_process(
    mut args: Vec<OsString>,
    version: &str,
    mut options: CommandOptions,
) -> io::Result<u8> {
    if let Err(code) = prepare_settings(&mut args, &mut options) {
        return Ok(code);
    }
    // Settings can require a private in-process Core even without arguments.
    // Only the default shared terminal launch is known to need no server pool.
    let shared_terminal = is_default_shared_terminal(&args, &options);
    let work = Box::pin(run_prepared(args, version, options));
    if shared_terminal {
        core_bootstrap_runtime::host::run_launcher(work)
    } else {
        core_bootstrap_runtime::host::run(work)
    }
}

fn is_default_shared_terminal(args: &[OsString], options: &CommandOptions) -> bool {
    options.with_tui && args.is_empty() && !options.settings.startup.is_active()
}

fn prepare_settings(args: &mut Vec<OsString>, options: &mut CommandOptions) -> Result<(), u8> {
    match LaunchSettings::parse(args) {
        Ok(settings) => options.settings = Arc::new(settings),
        Err(reason) => {
            eprintln!("codeagent: {reason}");
            return Err(1);
        }
    }
    Ok(())
}

async fn run_prepared(
    args: Vec<OsString>,
    version: &str,
    options: CommandOptions,
) -> io::Result<u8> {
    let mut runtime = BuiltinRuntime::new();
    let draining = Arc::new(AtomicBool::new(false));
    let login = platform_login::LoginInterruption::new();
    let (exit, requests) = AppExit::channel();
    let (ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(worktree::normalize(args), exit, state);
    let private = super::private_runs::Delivery::default();
    let result = async {
        Box::pin(assemble(
            &mut runtime,
            host,
            version,
            options,
            draining.clone(),
            &login,
            private.clone(),
        ))
        .await?;
        let completion = async {
            ready.commit();
            requests.await
        };
        tokio::pin!(completion);
        let mut interrupted = false;
        loop {
            tokio::select! {
                biased;
                signal = tokio::signal::ctrl_c() => {
                    signal?;
                    if draining.load(Ordering::SeqCst) && !interrupted {
                        // The service handles its first interrupt and drains in this process.
                        interrupted = true;
                        continue;
                    }
                    if login.cancel_if_active() {
                        // Let the identity plugin report the terminal outcome and retire its mount.
                        break match tokio::time::timeout(INTERRUPT_GRACE, &mut completion).await {
                            Ok(Ok(code)) => Ok(code),
                            Ok(Err(_)) | Err(_) => Ok(2),
                        };
                    }
                    break Ok(2);
                }
                result = &mut completion => break result.map_err(io::Error::other),
            }
        }
    }
    .await;
    if result.is_err() {
        ready.fail();
    }
    ready.close();
    if let Err(error) = runtime.shutdown().await {
        if matches!(result, Ok(0)) {
            return Err(error);
        }
        let _ = writeln!(
            io::stderr().lock(),
            "CodeAgent command cleanup error: {error}"
        );
    }
    if matches!(result, Ok(0))
        && let Some(record) = private.get().cloned()
    {
        let _ = tokio::task::spawn_blocking(move || record.delivered()).await;
    }
    result
}

async fn assemble(
    runtime: &mut BuiltinRuntime,
    host: CmdlineHostConfig,
    version: &str,
    options: CommandOptions,
    draining: Arc<AtomicBool>,
    login: &platform_login::LoginInterruption,
    private: super::private_runs::Delivery,
) -> io::Result<()> {
    let extension = take_extension();
    let args = runtime
        .mount_service::<_, CmdlineArgs>(CmdlineHostPlugin, host)
        .await?;
    let implicit_tui = is_default_shared_terminal(args.as_slice(), &options);
    runtime
        .mount_service::<_, CommandRegistry>(
            CliPlugin,
            CliConfig::new(Output::new(io::stdout(), io::stderr()))
                .with_before_execute_exemptions(PUBLIC_COMMAND_IDS),
        )
        .await?;
    let launcher = Arc::new(Launcher {
        draining,
        extension: extension.clone(),
        build: options.build,
        settings: options.settings.clone(),
    });
    if options.with_tui {
        let tui = PluginId::from(TUI_PLUGIN_ID);
        runtime
            .mount(
                tui.clone(),
                TuiCommandGroupPlugin,
                Some(launcher.clone() as Arc<dyn LocalTuiHost>),
            )
            .await?;
        if runtime.settled_state(&tui).await? != Some(FiberState::Active) {
            return Err(io::Error::other("CLI TUI command group did not activate"));
        }
    }
    // Empty product argv selects only the TUI fallback. Keep normal dispatch,
    // pre-execution interception and login on both paths.
    if !implicit_tui {
        Box::pin(register_explicit_commands(
            runtime, launcher, version, options, private,
        ))
        .await?;
    }
    platform_login::register(runtime, extension, login).await
}

async fn register_explicit_commands(
    runtime: &mut BuiltinRuntime,
    launcher: Arc<Launcher>,
    version: &str,
    options: CommandOptions,
    private: super::private_runs::Delivery,
) -> io::Result<()> {
    runtime
        .mount_service::<_, ServerLaunchService>(
            ServerLaunchPlugin,
            launcher as Arc<dyn ServerLaunchBackend>,
        )
        .await?;
    let serve = PluginId::from(SERVE_PLUGIN_ID);
    runtime
        .mount(serve.clone(), ServeCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&serve).await? != Some(FiberState::Active) {
        return Err(io::Error::other("CLI serve command group did not activate"));
    }
    // 插件命令只做适配：校验由插件管理模块的服务完成。
    runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
        .await?;
    let context = runtime.context();
    runtime
        .mount_service::<_, PluginCheckService>(
            PluginCheckHostPlugin,
            Arc::new(PackageVerifier(context)) as Arc<dyn PluginCheckBackend>,
        )
        .await?;
    let management = PluginId::from(PluginManagementHost::NAME);
    let management_host = Arc::new(PluginManagementLoader {
        loader: runtime.plugin_host().await?,
        root: runtime.context(),
    });
    runtime
        .mount(
            management.clone(),
            PluginManagementHostPlugin,
            management_host as Arc<dyn PluginManagementBackend>,
        )
        .await?;
    if runtime.settled_state(&management).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI plugin management host did not activate",
        ));
    }
    let plugin = PluginId::from(PLUGIN_COMMANDS_PLUGIN_ID);
    runtime.mount(plugin.clone(), PluginCommands, ()).await?;
    if runtime.settled_state(&plugin).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI plugin command group did not activate",
        ));
    }
    let mcp_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(McpService::NAME),
            McpHostPlugin,
            Arc::new(McpLoader {
                loader: mcp_loader,
                root: runtime.context(),
            }) as Arc<dyn McpBackend>,
        )
        .await?;
    let mcp = PluginId::from(MCP_PLUGIN_ID);
    runtime
        .mount(mcp.clone(), McpCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&mcp).await? != Some(FiberState::Active) {
        return Err(io::Error::other("CLI mcp command group did not activate"));
    }
    let agent_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(AgentService::NAME),
            AgentHostPlugin,
            Arc::new(AgentLoader {
                loader: agent_loader,
                root: runtime.context(),
            }) as Arc<dyn AgentBackend>,
        )
        .await?;
    let agents = PluginId::from(AGENT_PLUGIN_ID);
    runtime
        .mount(agents.clone(), AgentCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&agents).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI agents command group did not activate",
        ));
    }
    let skill_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(SkillService::NAME),
            SkillHostPlugin,
            Arc::new(SkillLoader {
                loader: skill_loader,
                root: runtime.context(),
            }) as Arc<dyn SkillBackend>,
        )
        .await?;
    let skills = PluginId::from(SKILL_PLUGIN_ID);
    runtime
        .mount(skills.clone(), SkillCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&skills).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI skills command group did not activate",
        ));
    }
    let command_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(CommandService::NAME),
            CommandHostPlugin,
            Arc::new(CommandLoader {
                loader: command_loader,
                root: runtime.context(),
            }) as Arc<dyn CommandBackend>,
        )
        .await?;
    let commands = PluginId::from(COMMAND_PLUGIN_ID);
    runtime
        .mount(commands.clone(), CommandCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&commands).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI command command group did not activate",
        ));
    }
    let session_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(SessionService::NAME),
            SessionHostPlugin,
            Arc::new(SessionLoader {
                loader: session_loader,
                root: runtime.context(),
            }) as Arc<dyn SessionMount>,
        )
        .await?;
    let sessions = PluginId::from(SESSION_PLUGIN_ID);
    runtime
        .mount(sessions.clone(), SessionCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&sessions).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI sessions command group did not activate",
        ));
    }
    let model_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(ModelService::NAME),
            ModelHostPlugin,
            Arc::new(ModelLoader {
                loader: model_loader,
            }) as Arc<dyn ModelMount>,
        )
        .await?;
    let models = PluginId::from(MODEL_PLUGIN_ID);
    runtime
        .mount(models.clone(), ModelCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&models).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI models command group did not activate",
        ));
    }
    let update_loader = runtime.plugin_host().await?;
    runtime
        .mount(
            PluginId::from(UpdateService::NAME),
            UpdateHostPlugin,
            Arc::new(UpdateLoader {
                loader: update_loader,
                root: runtime.context(),
                build: options.build,
            }) as Arc<dyn UpdateMount>,
        )
        .await?;
    let updates = PluginId::from(UPDATE_PLUGIN_ID);
    runtime
        .mount(updates.clone(), UpdateCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&updates).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI update command group did not activate",
        ));
    }
    runtime
        .mount_service::<_, HeadlessService>(
            HeadlessHostPlugin,
            Arc::new(HeadlessRunner {
                build: options.build,
                settings: options.settings,
                private,
            }) as Arc<dyn HeadlessBackend>,
        )
        .await?;
    let headless = PluginId::from(HEADLESS_PLUGIN_ID);
    runtime
        .mount(headless.clone(), HeadlessCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&headless).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI headless command group did not activate",
        ));
    }
    let system = PluginId::from(SYSTEM_PLUGIN_ID);
    runtime
        .mount(system.clone(), GenerateCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&system).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI system command group did not activate",
        ));
    }
    runtime
        .mount_service::<_, codeagent_plugin_cli_flag_commands::HealthCheckService>(
            HealthCheckHostPlugin,
            Arc::new(HealthProbe) as Arc<dyn HealthCheckBackend>,
        )
        .await?;
    let id = PluginId::from(PLUGIN_ID);
    runtime
        .mount(
            id.clone(),
            FlagCommandGroupPlugin,
            FlagGroupConfig::new("CodeAgent", version),
        )
        .await?;
    if runtime.settled_state(&id).await? != Some(FiberState::Active) {
        return Err(io::Error::other("CLI flag command group did not activate"));
    }
    Ok(())
}

/// Starts the same server as the legacy `serve` entry, in this process.
struct Launcher {
    draining: Arc<AtomicBool>,
    extension: PlatformLoginExtension,
    build: BuildMetadata,
    settings: Arc<LaunchSettings>,
}

impl ServerLaunchBackend for Launcher {
    fn launch(&self, request: ServerLaunch) -> ServerRun {
        let draining = self.draining.clone();
        let extension = self.extension.clone();
        let build = self.build;
        Box::pin(async move {
            let options = sdk_serve::launch_options(request)?;
            // 与旧 `serve` 入口相同：启动新服务，并在监听后写出就绪行。
            draining.store(true, Ordering::SeqCst);
            // 命令框架入口不装配特性开关提供者，与 main_with_commands 的行为一致。
            let served = with_extension(
                extension,
                super::run_service(
                    options,
                    Some(sdk_serve::Ready::Stdout),
                    false,
                    None,
                    None,
                    build,
                ),
            )
            .await;
            draining.store(false, Ordering::SeqCst);
            served
        })
    }
}

impl LocalTuiHost for Launcher {
    fn external_server_configured(&self) -> bool {
        // The environment plugin lives in the service we are deciding whether to start.
        ["CODEAGENT_SERVER_URL", "CODEAGENT_DEV_SERVER_URL"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
    }

    fn run(
        &self,
        mut terminal: TerminalClient,
        mode: LocalCoreMode,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = io::Result<()>> + Send + '_>> {
        Box::pin(async move {
            if let Some(name) = terminal.worktree() {
                let checkout = worktree::create(std::env::current_dir()?, name.to_owned()).await?;
                terminal.bind_workspace(&checkout);
            }
            let lease = self.settings.data_directory()?;
            let directory = lease.path;
            terminal.set_flag_settings_path(self.settings.path.as_deref());
            if mode == LocalCoreMode::Shared && !self.settings.startup.is_active() {
                use super::service_manager::resident::Open;
                let open = if terminal.opens_interactively() {
                    Open::Interactive
                } else {
                    Open::Automatic
                };
                let shared_directory = directory.clone();
                let connection = tokio::task::spawn_blocking(move || {
                    super::service_manager::resident::connect(&directory, open)
                })
                .await
                .map_err(io::Error::other)??;
                terminal.connect_resident(
                    connection.address,
                    &connection.token,
                    &shared_directory,
                    &std::env::current_exe()?,
                )?;
                core_bootstrap_runtime::host::release_startup_memory();
                let trim_task = tokio::spawn(async {
                    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                    core_bootstrap_runtime::host::release_startup_memory();
                });
                let result = terminal.run(std::future::pending()).await;
                trim_task.abort();
                return result;
            }
            // 显式设置已由带锁的独立槽位隔离，复用该槽位保留它自己的历史。
            let data_dir = if self.settings.startup.is_active() {
                directory
            } else {
                super::private_runs::Run::create(&directory)?
                    .path()
                    .canonicalize()?
            };
            let launch =
                ServerLaunch::new(Some(data_dir), Some("127.0.0.1"), Some("0"), None, None)
                    .map_err(|error| io::Error::other(error.to_string()))?;
            let mut options = sdk_serve::launch_options(launch)?;
            options.settings = self.settings.as_ref().clone();
            let (ready, listening) = tokio::sync::oneshot::channel();
            let (terminal_lifetime, closed) = tokio::sync::oneshot::channel();
            let (stopping, stopped) = tokio::sync::oneshot::channel();
            let sdk = Some(sdk_serve::Ready::Terminal {
                ready,
                closed,
                stopping,
            });
            self.draining.store(true, Ordering::SeqCst);
            let server = Box::pin(with_extension(
                self.extension.clone(),
                Box::pin(super::run_service(
                    options, sdk, false, None, None, self.build,
                )),
            ));
            let client = async {
                let _lifetime = terminal_lifetime;
                let Ok((address, token)) = listening.await else {
                    return Ok(());
                };
                terminal.connect(address, &token)?;
                terminal
                    .run(async {
                        let _ = stopped.await;
                    })
                    .await
            };
            let (served, displayed) = tokio::join!(server, client);
            self.draining.store(false, Ordering::SeqCst);
            served.and(displayed)
        })
    }
}

/// Mounts plugin management on demand for the `plugin` management commands.
struct PluginManagementLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
}

impl PluginManagementBackend for PluginManagementLoader {
    fn open(&self) -> PluginManagementOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        Box::pin(async move {
            let (lock, config) = tokio::task::spawn_blocking(|| {
                let data_dir = super::resident_data_dir::default_data_dir()?;
                let lock =
                    core_bootstrap_runtime::host::lock_data_dir(&data_dir).map_err(|error| {
                        if error.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "plugin management data directory is already in use",
                            )
                        } else {
                            error
                        }
                    })?;
                let config = PluginConfig::from_env().map_err(io::Error::other)?;
                Ok::<_, io::Error>((Arc::new(lock), config))
            })
            .await
            .map_err(io::Error::other)??;
            let id = PluginId::from(PluginManagementService::NAME);
            let prepared =
                cordis_plugin_sdk::PreparedPlugin::prepare(PluginManagementPlugin, config)
                    .map_err(io::Error::other)?;
            let entry = loader.install(id.as_str(), prepared).await?;
            if entry.state().state != FiberState::Active {
                let _ = entry.dispose().await;
                return Err(io::Error::other(
                    "plugin management did not become active in the CLI process",
                ));
            }
            let service = root
                .get::<PluginManagementService>()
                .map_err(io::Error::other)?;
            let service = Arc::clone(service.trace(root.clone()).original());
            let retire = Box::pin(async move {
                let _lock = lock;
                loader.retire(id.as_str()).await.map(|_| ())
            });
            Ok(PluginManagementLease::new(service, retire))
        })
    }
}

/// Mounts the skill catalog on demand for the `skills` commands.
struct SkillLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
}

impl SkillBackend for SkillLoader {
    fn open(&self) -> SkillOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        Box::pin(async move {
            let (lock, config) = tokio::task::spawn_blocking(|| {
                let data_dir = super::resident_data_dir::default_data_dir()?;
                let lock =
                    core_bootstrap_runtime::host::lock_data_dir(&data_dir).map_err(|error| {
                        if error.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "skill catalog data directory is already in use",
                            )
                        } else {
                            error
                        }
                    })?;
                Ok::<_, io::Error>((Arc::new(lock), data_dir))
            })
            .await
            .map_err(io::Error::other)??;
            let config = codeagent_plugin_skill_management::SkillConfig::for_data_dir(&config);
            let prepared = cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_skill_management::SkillPlugin,
                config,
            )
            .map_err(io::Error::other)?;
            let entry = loader
                .install(skill_command_contracts::SkillCatalogService::NAME, prepared)
                .await?;
            if entry.state().state != FiberState::Active {
                let _ = entry.dispose().await;
                return Err(io::Error::other(
                    "the skill catalog did not become active in the CLI process",
                ));
            }
            let service = root
                .get::<skill_command_contracts::SkillCatalogService>()
                .map_err(io::Error::other)?;
            let service = Arc::clone(service.trace(root.clone()).original());
            let retire = Box::pin(async move {
                let _lock = lock;
                loader
                    .retire(skill_command_contracts::SkillCatalogService::NAME)
                    .await
                    .map(|_| ())
            });
            Ok(SkillLease::new(service, retire))
        })
    }
}

/// Mounts the command catalog on demand for the `command` commands.
struct CommandLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
}

impl CommandBackend for CommandLoader {
    fn open(&self) -> CommandOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        Box::pin(async move {
            let (lock, config) = tokio::task::spawn_blocking(|| {
                let data_dir = super::resident_data_dir::default_data_dir()?;
                let lock =
                    core_bootstrap_runtime::host::lock_data_dir(&data_dir).map_err(|error| {
                        if error.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "command catalog data directory is already in use",
                            )
                        } else {
                            error
                        }
                    })?;
                let config = match std::env::current_dir() {
                    Ok(cwd) => codeagent_plugin_command_management::CommandConfig::for_cwd(&cwd),
                    Err(_) => {
                        codeagent_plugin_command_management::CommandConfig::without_project_root()
                    }
                };
                Ok::<_, io::Error>((Arc::new(lock), config))
            })
            .await
            .map_err(io::Error::other)??;
            let prepared = cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_command_management::CommandPlugin,
                config,
            )
            .map_err(io::Error::other)?;
            let entry = loader
                .install(
                    skill_command_contracts::CommandCatalogService::NAME,
                    prepared,
                )
                .await?;
            if entry.state().state != FiberState::Active {
                let _ = entry.dispose().await;
                return Err(io::Error::other(
                    "the command catalog did not become active in the CLI process",
                ));
            }
            let service = root
                .get::<skill_command_contracts::CommandCatalogService>()
                .map_err(io::Error::other)?;
            let service = Arc::clone(service.trace(root.clone()).original());
            let retire = Box::pin(async move {
                let _lock = lock;
                loader
                    .retire(skill_command_contracts::CommandCatalogService::NAME)
                    .await
                    .map(|_| ())
            });
            Ok(CommandLease::new(service, retire))
        })
    }
}

/// Mounts the user settings on demand for the `models` command.
struct ModelLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
}

impl ModelMount for ModelLoader {
    fn open(&self) -> ModelOpen {
        let loader = self.loader.clone();
        Box::pin(async move {
            let prepared = cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_configuration_and_feature_flags::SettingsPlugin,
                None,
            )
            .map_err(io::Error::other)?;
            let entry = loader
                .install(
                    configuration_and_feature_flags_contracts::services::SettingsProvider::NAME,
                    prepared,
                )
                .await?;
            if entry.state().state != FiberState::Active {
                let _ = entry.dispose().await;
                return Err(io::Error::other(
                    "the settings plugin did not become active in the CLI process",
                ));
            }
            let backend: Arc<dyn ModelBackend> = Arc::new(ConfiguredModels);
            let retire = Box::pin(async move {
                loader
                    .retire(
                        configuration_and_feature_flags_contracts::services::SettingsProvider::NAME,
                    )
                    .await
                    .map(|_| ())
            });
            Ok(ModelLease::new(backend, retire))
        })
    }
}

struct ConfiguredModels;

impl ModelBackend for ConfiguredModels {
    fn list(&self) -> ModelList {
        Box::pin(async move {
            let providers = tokio::task::spawn_blocking(|| {
                let user = configured_user_settings()?;
                let management = codeagent_plugin_model_custom::ProviderManagement::new(
                    user.unwrap_or_default(),
                    provider_policy(),
                )?;
                let summaries = management
                    .list(|| Ok(None))
                    .map_err(|error| io::Error::other(format!("{error:?}")))?;
                Ok::<_, io::Error>(summaries)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
            providers
                .iter()
                .map(|summary| {
                    serde_json::to_value(summary)
                        .map(|value| ModelProvider {
                            id: value["providerId"].as_str().unwrap_or_default().to_owned(),
                            models: value["models"]
                                .as_array()
                                .map(|items| {
                                    items
                                        .iter()
                                        .filter_map(|item| item.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default(),
                            default_model: value["mainModel"].as_str().map(str::to_owned),
                            unavailable_reason: value["readonlyReason"].as_str().map(str::to_owned),
                        })
                        .map_err(|error| error.to_string())
                })
                .collect()
        })
    }
}

fn provider_policy() -> codeagent_plugin_model_custom::ProviderManagementPolicy {
    codeagent_plugin_model_custom::ProviderManagementPolicy {
        valid_base_url: codeagent_plugin_cac_llm::HttpsModelGateway::is_supported_base_url,
        has_environment_credential: |name| {
            std::env::var(name)
                .ok()
                .map(zeroize::Zeroizing::new)
                .is_some_and(|value| !value.trim().is_empty())
        },
        profile_available: |profile| {
            codeagent_plugin_cac_llm::HttpsCodecRegistry::builtins().contains(profile)
        },
        protect_credential:
            codeagent_plugin_identity_and_credentials::protect_settings_model_credential,
    }
}

fn configured_default_model() -> io::Result<Option<(String, String)>> {
    let Some(document) = configured_user_settings()? else {
        return Ok(None);
    };
    let provider = document.get("provider").and_then(|value| value.as_str());
    let model = document.get("model").and_then(|value| value.as_str());
    if let (Some(provider), Some(model)) = (provider, model)
        && !provider.trim().is_empty()
        && !model.trim().is_empty()
    {
        return Ok(Some((provider.to_owned(), model.to_owned())));
    }
    let providers = document
        .get("enterprise")
        .and_then(|value| value.get("providers"))
        .and_then(|value| value.as_object());
    let Some((provider, value)) = providers.and_then(|providers| providers.iter().next()) else {
        return Ok(None);
    };
    let model = value
        .get("mainModel")
        .and_then(|value| value.as_str())
        .filter(|model| !model.trim().is_empty());
    Ok(model.map(|model| (provider.clone(), model.to_owned())))
}

fn configured_user_settings()
-> io::Result<Option<configuration_and_feature_flags_contracts::settings::Document>> {
    let paths =
        codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths::from_env()
            .map_err(|_| io::Error::other("could not resolve the user settings directory"))?;
    let file = paths.user_dir.join("settings.json");
    if !file.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(&file)?;
    let document =
        codeagent_plugin_configuration_and_feature_flags::settings::document::parse_file(&bytes)
            .map_err(|_| io::Error::other("could not parse the user settings file"))?;
    Ok(Some(document))
}

/// Mounts the release query facade on demand for the `update` command.
struct UpdateLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
    build: BuildMetadata,
}

impl UpdateMount for UpdateLoader {
    fn open(&self) -> UpdateOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        let build = self.build;
        Box::pin(async move {
            let config =
                super::product_releases::query_config(false, build).map_err(io::Error::other)?;
            let Some(config) = config else {
                let backend: Arc<dyn UpdateBackend> = Arc::new(NoUpdateSource);
                return Ok(UpdateLease::new(backend, Box::pin(async { Ok(()) })));
            };
            let (shutdown, _) = tokio::sync::watch::channel(false);
            let prepared = cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_updates_and_operations::ReleaseQueryPlugin::new(shutdown),
                config,
            )
            .map_err(io::Error::other)?;
            let entry = loader
                .install(
                    updates_and_operations_contracts::service::UpdateFacadeService::NAME,
                    prepared,
                )
                .await?;
            if entry.state().state != FiberState::Active {
                let _ = entry.dispose().await;
                return Err(io::Error::other(
                    "the update facade did not become active in the CLI process",
                ));
            }
            let facade = root
                .get::<updates_and_operations_contracts::service::UpdateFacadeService>()
                .map_err(io::Error::other)?;
            let facade = Arc::clone(facade.trace(root.clone()).original());
            let retire = Box::pin(async move {
                loader
                    .retire(updates_and_operations_contracts::service::UpdateFacadeService::NAME)
                    .await
                    .map(|_| ())
            });
            Ok(UpdateLease::new(Arc::new(FacadeUpdates { facade }), retire))
        })
    }
}

struct NoUpdateSource;

impl UpdateBackend for NoUpdateSource {
    fn run(&self) -> UpdateRun {
        Box::pin(async {
            Ok(UpdateReport {
                current_version: core_bootstrap_runtime::host::PRODUCT_VERSION.to_owned(),
                offered_version: None,
                outcome: UpdateOutcome::NotConfigured,
            })
        })
    }
}

struct FacadeUpdates {
    facade: Arc<updates_and_operations_contracts::service::UpdateFacadeService>,
}

impl UpdateBackend for FacadeUpdates {
    fn run(&self) -> UpdateRun {
        let facade = Arc::clone(&self.facade);
        Box::pin(async move {
            use futures_util::StreamExt;
            use updates_and_operations_contracts::service::UpdateFacade as _;
            use updates_and_operations_contracts::updates::{
                DownloadInput, InstallInput, TransferEvent, UpdateError,
            };
            let info = facade
                .check_update()
                .await
                .map_err(|error| format!("{error:?}"))?;
            let Some(offer) = info.offer else {
                return Ok(UpdateReport {
                    current_version: info.current_version,
                    offered_version: None,
                    outcome: UpdateOutcome::UpToDate,
                });
            };
            let receipt = match facade
                .download_update(DownloadInput {
                    url: offer.package.download_url.clone(),
                    sha256: offer.package.sha256.clone(),
                    dest_path: None,
                })
                .next()
                .await
            {
                Some(TransferEvent::Complete(Ok(receipt))) => receipt,
                Some(TransferEvent::Complete(Err(error))) => {
                    return Err(format!("{error:?}"));
                }
                _ => return Err("the update download did not complete".to_owned()),
            };
            let result = match facade
                .install_update(InstallInput {
                    local_path: receipt.local_path,
                })
                .await
            {
                Ok(result) => result,
                Err(UpdateError::NoOffer) => {
                    return Ok(UpdateReport {
                        current_version: info.current_version,
                        offered_version: None,
                        outcome: UpdateOutcome::UpToDate,
                    });
                }
                Err(error) => return Err(format!("{error:?}")),
            };
            Ok(UpdateReport {
                current_version: info.current_version,
                offered_version: Some(result.installed_version),
                outcome: UpdateOutcome::Installed,
            })
        })
    }
}

/// Mounts the session runtime on demand for the `sessions` commands.
struct SessionLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
}

struct MountedSession {
    sessions: Arc<context_management_contracts::session::service::SessionService>,
}

impl SessionBackend for MountedSession {
    fn list(&self, all: bool, directory: Option<&Path>) -> SessionList {
        let sessions = Arc::clone(&self.sessions);
        let directory = directory.map(|path| path.to_path_buf());
        Box::pin(async move {
            let params = context_management_contracts::session::ListSessionsParams {
                directory,
                scope: Some(if all {
                    context_management_contracts::session::session::SessionScope::All
                } else {
                    context_management_contracts::session::session::SessionScope::Project
                }),
                ..Default::default()
            };
            sessions
                .api
                .list_sessions(params)
                .await
                .map(|items| {
                    items
                        .into_iter()
                        .map(|item| SessionEntry {
                            id: item.info.id.to_string(),
                            title: item.title,
                            directory: Some(item.info.directory.to_string_lossy().into_owned()),
                            message_count: item.message_count,
                            file_size: item.file_size,
                            updated_at: item.info.time.updated,
                        })
                        .collect()
                })
                .map_err(|error| format!("{error:?}"))
        })
    }

    fn delete(&self, id: &str) -> SessionDelete {
        let sessions = Arc::clone(&self.sessions);
        let id = id.to_owned();
        Box::pin(async move {
            match sessions
                .api
                .delete_session(&core_contracts::SessionId::from(id))
                .await
            {
                Ok(()) => Ok(true),
                Err(context_management_contracts::session::SessionError::NotFound) => Ok(false),
                Err(error) => Err(format!("{error:?}")),
            }
        })
    }
}

impl SessionMount for SessionLoader {
    fn open(&self) -> SessionOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        Box::pin(async move {
            let (lock, data_dir) = tokio::task::spawn_blocking(|| {
                let data_dir = super::resident_data_dir::default_data_dir()?;
                let lock =
                    core_bootstrap_runtime::host::lock_data_dir(&data_dir).map_err(|error| {
                        if error.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "session data directory is already in use",
                            )
                        } else {
                            error
                        }
                    })?;
                Ok::<_, io::Error>((Arc::new(lock), data_dir))
            })
            .await
            .map_err(io::Error::other)??;
            // 会话元数据库与常驻服务一样放在配置根 `<data-dir>/.cac` 下。
            let config_home = data_dir.join(".cac");
            let mut mounted: Vec<String> = Vec::new();
            macro_rules! mount {
                ($name:expr, $plugin:expr, $config:expr) => {{
                    let prepared = cordis_plugin_sdk::PreparedPlugin::prepare($plugin, $config)
                        .map_err(io::Error::other)?;
                    let entry = loader.install($name, prepared).await?;
                    if entry.state().state != FiberState::Active {
                        let _ = entry.dispose().await;
                        return Err(io::Error::other(format!(
                            "a session runtime plugin did not become active: {}",
                            $name
                        )));
                    }
                    mounted.push($name.to_owned());
                }};
            }
            mount!(
                context_management_contracts::transcript::service::TranscriptService::NAME,
                codeagent_plugin_session_management::codeagent::transcript::Transcript::new(),
                ()
            );
            mount!(
                "codeagent.transcript-jsonl",
                codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::TranscriptJsonl,
                codeagent_plugin_session_management::codeagent::transcript_jsonl::JsonlStoreConfig::new(
                    config_home.clone(),
                )
            );
            mount!(
                context_management_contracts::session::service::SessionMetaService::NAME,
                codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin,
                codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig {
                    config_home: Some(config_home.clone()),
                    db_path: None,
                }
            );
            mount!(
                context_management_contracts::session::service::SessionService::NAME,
                codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin,
                codeagent_plugin_session_management::codeagent::session::config::SessionConfig {
                    config_home: config_home.clone(),
                    ..codeagent_plugin_session_management::codeagent::session::config::SessionConfig::from_env()
                }
            );
            let sessions = root
                .get::<context_management_contracts::session::service::SessionService>()
                .map_err(io::Error::other)?;
            let sessions = Arc::clone(sessions.trace(root.clone()).original());
            let retire = Box::pin(async move {
                let _lock = lock;
                let mut failure = None;
                for name in mounted.iter().rev() {
                    if let Err(error) = loader.retire(name).await {
                        failure = Some(error);
                    }
                }
                match failure {
                    Some(error) => Err(io::Error::other(error.to_string())),
                    None => Ok(()),
                }
            });
            Ok(SessionLease::new(
                Arc::new(MountedSession { sessions }),
                retire,
            ))
        })
    }
}

/// Mounts the agent catalog on demand for the `agents` commands.
struct AgentLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
}

impl AgentBackend for AgentLoader {
    fn open(&self) -> AgentOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        Box::pin(async move {
            let (lock, config) = tokio::task::spawn_blocking(|| {
                let data_dir = super::resident_data_dir::default_data_dir()?;
                let lock =
                    core_bootstrap_runtime::host::lock_data_dir(&data_dir).map_err(|error| {
                        if error.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "agent catalog data directory is already in use",
                            )
                        } else {
                            error
                        }
                    })?;
                let config = match std::env::current_dir() {
                    Ok(cwd) => codeagent_plugin_subagent_management::SubagentConfig::for_cwd(&cwd),
                    Err(_) => {
                        codeagent_plugin_subagent_management::SubagentConfig::without_project_root()
                    }
                };
                Ok::<_, io::Error>((Arc::new(lock), config))
            })
            .await
            .map_err(io::Error::other)??;
            let prepared = cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_subagent_management::SubagentManagementPlugin,
                config,
            )
            .map_err(io::Error::other)?;
            let entry = loader
                .install(
                    subagent_management_contracts::SubagentCatalogService::NAME,
                    prepared,
                )
                .await?;
            if entry.state().state != FiberState::Active {
                let _ = entry.dispose().await;
                return Err(io::Error::other(
                    "the agent catalog did not become active in the CLI process",
                ));
            }
            let service = root
                .get::<subagent_management_contracts::SubagentCatalogService>()
                .map_err(io::Error::other)?;
            let service = Arc::clone(service.trace(root.clone()).original());
            let retire = Box::pin(async move {
                let _lock = lock;
                loader
                    .retire(subagent_management_contracts::SubagentCatalogService::NAME)
                    .await
                    .map(|_| ())
            });
            Ok(AgentLease::new(service, retire))
        })
    }
}

/// Mounts the tool runtime, the subprocess executor and the MCP client on demand.
struct McpLoader {
    loader: codeagent_plugin_plugin_framework::BuiltinPluginHost,
    root: cordis_rs::Context,
}

impl McpBackend for McpLoader {
    fn open(&self) -> McpOpen {
        let loader = self.loader.clone();
        let root = self.root.clone();
        Box::pin(async move {
            let (lock, tool_cwd) = tokio::task::spawn_blocking(|| {
                let data_dir = super::resident_data_dir::default_data_dir()?;
                let lock =
                    core_bootstrap_runtime::host::lock_data_dir(&data_dir).map_err(|error| {
                        if error.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "mcp data directory is already in use",
                            )
                        } else {
                            error
                        }
                    })?;
                let tool_cwd = std::env::current_dir()?;
                Ok::<_, io::Error>((Arc::new(lock), tool_cwd))
            })
            .await
            .map_err(io::Error::other)??;
            let authority = Arc::new(tool_execution_contracts::ToolAuthority::new());
            let recorder = tool_recorder()?;
            let host = codeagent_plugin_tool_runtime::ToolRuntimeHost::new(
                Arc::clone(&authority),
                codeagent_plugin_tool_runtime::ToolRuntimeLimits::default(),
                tokio::runtime::Handle::current(),
                recorder,
            )
            .map_err(io::Error::other)?;
            let mounted = async {
                let tools = loader
                    .install(
                        tool_execution_contracts::ToolRuntimeService::NAME,
                        cordis_plugin_sdk::PreparedPlugin::prepare(
                            codeagent_plugin_tool_runtime::ToolRuntimeProviderPlugin,
                            Arc::new(host),
                        )
                        .map_err(io::Error::other)?,
                    )
                    .await?;
                let native = Arc::new(
                    codeagent_plugin_local_subprocess_executor::LocalSubprocessHost::new(
                        codeagent_plugin_local_subprocess_executor::LocalSubprocessHostConfig {
                            capacity: std::num::NonZeroUsize::new(64)
                                .ok_or_else(|| io::Error::other("capacity"))?,
                            retirement_observation_timeout: Duration::from_secs(10),
                            post_kill_confirmation_timeout: Duration::from_secs(5),
                        },
                    )
                    .map_err(io::Error::other)?,
                );
                let subprocess = loader
                    .install(
                        subprocess_contracts::SubprocessExecutorService::NAME,
                        cordis_plugin_sdk::PreparedPlugin::prepare(
                            codeagent_plugin_local_subprocess_executor::LocalSubprocessExecutorPlugin,
                            native.executor(),
                        )
                        .map_err(io::Error::other)?,
                    )
                    .await?;
                let config = codeagent_plugin_mcp::McpConfig::new(
                    &tool_cwd,
                    Arc::new(core_bootstrap_runtime::host::LocalStdioLauncher::new(
                        Arc::new(
                            root.get::<subprocess_contracts::SubprocessExecutorService>()
                                .map_err(io::Error::other)?
                                .call(|service, _| service.clone())
                                .map_err(io::Error::other)?,
                        ),
                    )),
                )
                .with_tool_scope(authority.root_scope());
                let mcp = loader
                    .install(
                        mcp_contracts::McpService::NAME,
                        cordis_plugin_sdk::PreparedPlugin::prepare(
                            codeagent_plugin_mcp::McpPlugin,
                            config,
                        )
                        .map_err(io::Error::other)?,
                    )
                    .await?;
                Ok::<_, io::Error>((tools, subprocess, mcp, native))
            }
            .await;
            let (tools, subprocess, mcp, native) = match mounted {
                Ok(mounted) => mounted,
                Err(error) => {
                    return Err(error);
                }
            };
            for handle in [&tools, &subprocess, &mcp] {
                if handle.state().state != FiberState::Active {
                    return Err(io::Error::other(
                        "mcp did not become active in the CLI process",
                    ));
                }
            }
            let service = root
                .get::<mcp_contracts::McpService>()
                .map_err(io::Error::other)?;
            let service = Arc::clone(service.trace(root.clone()).original());
            let retire = Box::pin(async move {
                let _lock = lock;
                let _native = native;
                // 与服务端一致：MCP 客户端先于工具运行时退役，并通过 Loader 逐项注销。
                let mut first = None;
                for id in [
                    mcp_contracts::McpService::NAME,
                    subprocess_contracts::SubprocessExecutorService::NAME,
                    tool_execution_contracts::ToolRuntimeService::NAME,
                ] {
                    if let Err(error) = loader.retire(id).await {
                        first.get_or_insert(error);
                    }
                }
                match first {
                    Some(error) => Err(io::Error::other(error.to_string())),
                    None => Ok(()),
                }
            });
            Ok(McpLease::new(service, retire))
        })
    }
}

fn tool_recorder() -> io::Result<observability_service_contracts::OperationRecorder> {
    use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
    let limit =
        |value: usize| std::num::NonZeroUsize::new(value).ok_or_else(|| io::Error::other("limit"));
    let limits = OperationRecordLimits {
        max_operations: limit(256)?,
        max_active: limit(128)?,
        max_marks: limit(32)?,
        max_query: limit(256)?,
        max_storage_bytes: limit(4 * 1024 * 1024)?,
    };
    OperationRecordsHost::new(limits)
        .map(|host| host.recorder())
        .map_err(|error| io::Error::other(error.to_string()))
}

/// Probes a disposable service the way the installer does.
struct HealthProbe;

impl HealthCheckBackend for HealthProbe {
    fn check(&self) -> HealthCheckRun {
        Box::pin(async move { super::product_releases::health_check().await })
    }
}

/// Verifies packages through the plugin manager service and the trusted launch keys.
struct PackageVerifier(cordis_rs::Context);

impl PluginCheckBackend for PackageVerifier {
    fn verify(&self, package: Vec<u8>) -> PluginCheckRun {
        let context = self.0.clone();
        Box::pin(async move {
            let trust = super::plugin_trust::build_keys()
                .map_err(|error| io::Error::other(error.to_string()))?;
            let verified = context
                .get::<PluginManagerService>()
                .map_err(io::Error::other)?
                .call(|service, _| service.verify_package(&package, &trust))
                .map_err(|error| io::Error::other(error.to_string()))?
                .map_err(|error| io::Error::other(error.to_string()))?;
            Ok(PackageCheck {
                plugin_id: verified.plugin().manifest.plugin_id.clone(),
                plugin_version: verified.plugin().manifest.plugin_version.clone(),
                publisher_id: verified.plugin().manifest.publisher_id.clone(),
                runtime_kind: format!("{:?}", verified.plugin().manifest.runtime_kind)
                    .to_lowercase(),
                package_sha256: verified.package_sha256().to_owned(),
            })
        })
    }
}
/// Runs one prompt on the service assembled the same way as the server start.
struct HeadlessRunner {
    build: BuildMetadata,
    settings: Arc<LaunchSettings>,
    private: super::private_runs::Delivery,
}

impl HeadlessBackend for HeadlessRunner {
    fn run(&self, mut request: HeadlessRequest) -> HeadlessRun {
        let build = self.build;
        let private = self.private.clone();
        let settings = self.settings.clone();
        Box::pin(async move {
            let shared = request.execution_mode
                == codeagent_plugin_cli_headless_commands::ExecutionMode::Shared;
            if shared && settings.startup.is_active() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "per-invocation settings require a private Core",
                ));
            }
            if request.model.is_none() {
                request.model = configured_default_model()?;
            }
            if let Some(name) = request.worktree.take() {
                if request.sdk_url.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--worktree requires a local Core connection",
                    ));
                }
                let root = request
                    .cwd
                    .take()
                    .ok_or_else(|| io::Error::other("missing worktree source directory"))?;
                request.cwd = Some(worktree::create(root, name).await?);
            }
            if shared {
                return super::shared_headless::run(request).await;
            }
            let root = super::resident_data_dir::default_data_dir()?;
            let record =
                tokio::task::spawn_blocking(move || super::private_runs::Run::create(&root))
                    .await
                    .map_err(io::Error::other)??;
            let data_dir = record.path().to_owned();
            let _ = private.set(record.clone());
            let launch =
                ServerLaunch::new(Some(data_dir), Some("127.0.0.1"), Some("0"), None, None)
                    .map_err(|error| io::Error::other(error.to_string()))?;
            let mut options = sdk_serve::launch_options(launch)?;
            if let Some(address) = request.model_address.take() {
                let (_, model) = request.model.as_ref().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "missing model for private provider",
                    )
                })?;
                options.model_provider = Some((address, model.clone()));
            }
            options.settings = settings.as_ref().clone();
            let (done, finished) = tokio::sync::oneshot::channel();
            Box::pin(super::run_service(
                options,
                None,
                false,
                None,
                Some(super::headless::Hook {
                    request,
                    done,
                    record,
                }),
                build,
            ))
            .await?;
            finished
                .await
                .map_err(|_| io::Error::other("the service stopped before the run finished"))?
        })
    }
}
