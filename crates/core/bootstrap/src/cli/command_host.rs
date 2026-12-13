//! Connect Core's process arguments and shutdown to the configured CLI plugins.

use std::{
    ffi::OsString,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cli_framework::{CliConfig, CliPlugin, Output};
use cmdline_contracts::{AppExit, CmdlineArgs, CommandRegistry, ReadyController};
use cmdline_host::{CmdlineHostConfig, CmdlineHostPlugin};
use codeagent_plugin_cli_flag_commands::{
    FlagCommandGroupPlugin, FlagGroupConfig, PLUGIN_ID, PUBLIC_COMMAND_IDS,
};
use codeagent_plugin_cli_headless_commands::{
    HeadlessBackend, HeadlessCommandGroupPlugin, HeadlessHostPlugin, HeadlessRequest, HeadlessRun,
    HeadlessService, PLUGIN_ID as HEADLESS_PLUGIN_ID,
};
use codeagent_plugin_cli_plugin_commands::{
    PLUGIN_ID as PLUGIN_COMMANDS_PLUGIN_ID, PackageCheck, PluginCheckBackend,
    PluginCheckHostPlugin, PluginCheckRun, PluginCheckService,
    PluginCommandGroupPlugin as PluginCommands,
};
use codeagent_plugin_cli_serve_commands::{
    PLUGIN_ID as SERVE_PLUGIN_ID, ServeCommandGroupPlugin, ServerLaunch, ServerLaunchBackend,
    ServerLaunchPlugin, ServerLaunchService, ServerRun,
};
use codeagent_plugin_cli_tui_commands::{
    LocalCoreMode, LocalTuiHost, PLUGIN_ID as TUI_PLUGIN_ID, TerminalClient, TuiCommandGroupPlugin,
};
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, PluginManagerService,
};
use cordis_rs::FiberState;
use core_contracts::PluginId;

use super::{BuildMetadata, CommandOptions, platform_login, sdk_serve};
use crate::{
    platform_login::{PlatformLoginExtension, take_extension, with_extension},
    service::builtin_runtime::BuiltinRuntime,
};

#[path = "command_host/worktree.rs"]
mod worktree;

const INTERRUPT_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/command_host.rs"]
mod tests;

pub(super) async fn run(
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
    runtime
        .mount_service::<_, CmdlineArgs>(CmdlineHostPlugin, host)
        .await?;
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
    let plugin = PluginId::from(PLUGIN_COMMANDS_PLUGIN_ID);
    runtime.mount(plugin.clone(), PluginCommands, ()).await?;
    if runtime.settled_state(&plugin).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI plugin command group did not activate",
        ));
    }
    runtime
        .mount_service::<_, HeadlessService>(
            HeadlessHostPlugin,
            Arc::new(HeadlessRunner(options.build, private)) as Arc<dyn HeadlessBackend>,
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
    platform_login::register(runtime, extension, login).await
}

/// Starts the same server as the legacy `serve` entry, in this process.
struct Launcher {
    draining: Arc<AtomicBool>,
    extension: PlatformLoginExtension,
    build: BuildMetadata,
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
            let directory = super::resident_data_dir::default_data_dir()?;
            if mode == LocalCoreMode::Shared {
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
                return terminal.run(std::future::pending()).await;
            }
            let private = super::private_runs::Run::create(&directory)?;
            let launch = ServerLaunch::new(
                Some(private.path().canonicalize()?),
                Some("127.0.0.1"),
                Some("0"),
                None,
                None,
            )
            .map_err(|error| io::Error::other(error.to_string()))?;
            let options = sdk_serve::launch_options(launch)?;
            let (ready, listening) = tokio::sync::oneshot::channel();
            let (terminal_lifetime, closed) = tokio::sync::oneshot::channel();
            let (stopping, stopped) = tokio::sync::oneshot::channel();
            let sdk = Some(sdk_serve::Ready::Terminal {
                ready,
                closed,
                stopping,
            });
            self.draining.store(true, Ordering::SeqCst);
            let server = with_extension(
                self.extension.clone(),
                super::run_service(options, sdk, false, None, None, self.build),
            );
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
struct HeadlessRunner(BuildMetadata, super::private_runs::Delivery);

impl HeadlessBackend for HeadlessRunner {
    fn run(&self, mut request: HeadlessRequest) -> HeadlessRun {
        let build = self.0;
        let private = self.1.clone();
        Box::pin(async move {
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
            if request.execution_mode
                == codeagent_plugin_cli_headless_commands::ExecutionMode::Shared
            {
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
            let (done, finished) = tokio::sync::oneshot::channel();
            super::run_service(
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
            )
            .await?;
            finished
                .await
                .map_err(|_| io::Error::other("the service stopped before the run finished"))?
        })
    }
}
