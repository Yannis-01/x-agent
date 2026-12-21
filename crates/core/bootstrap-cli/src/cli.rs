//! 单用户回环服务的命令行启动入口。

use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use codeagent_plugin_model_custom::CustomModelConfig;
use codeagent_plugin_model_providers::LoopbackModelProvider;
use configuration_and_feature_flags_contracts::services::feature_flags::{
    FeatureAttributes, FeatureEvaluation, FeatureFlagProvider, FeatureSource, OverrideLevel,
    RefreshFuture, RefreshOutcome,
};
pub use core_bootstrap_runtime::host::FeatureFlagStartup;
use core_bootstrap_runtime::host::FeatureFlagStartupFactory;
use core_bootstrap_runtime::host::ReadyOutput;
use core_bootstrap_runtime::mock_runtime::agent_loop::TextOperation;
use core_bootstrap_runtime::{AssemblyRequest, HostAssembly};
use core_bootstrap_runtime::{
    LocalService, ReasonCode, WasiMemoryBinding, WasiTextBinding, WorkerBinding,
};
use std::{
    env,
    ffi::OsString,
    io,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicU16, Ordering},
};

#[cfg(feature = "acp")]
#[path = "cli/acp.rs"]
mod acp;
#[cfg(feature = "acp")]
pub use acp::{AcpConnect, AcpStartup, local_acp_kernel};
#[path = "cli/builtin_persistence.rs"]
mod builtin_persistence;
#[path = "cli/checkpoint_key.rs"]
mod checkpoint_key;
#[path = "cli/command_host.rs"]
mod command_host;
mod process;
#[cfg(feature = "acp")]
pub use process::main_with_tui_acp;
#[cfg(test)]
use process::run_main;
pub use process::{
    main_with_commands, main_with_feature_flag_provider, main_with_tui, main_with_tui_build,
};
#[path = "cli/flag_file.rs"]
mod flag_file;
#[path = "cli/headless.rs"]
pub(crate) mod headless;
#[path = "cli/host_command.rs"]
mod host_command;
#[cfg(test)]
#[path = "../tests/unit/cli/tests/inspector.rs"]
mod inspector_cli_tests;
#[path = "cli/install_plugin.rs"]
mod install_plugin;
#[path = "cli/launch_settings.rs"]
mod launch_settings;
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
#[path = "cli/launcher_credentials.rs"]
mod launcher_credentials;
#[path = "cli/platform_login.rs"]
pub mod platform_login;
#[path = "cli/platform_stop.rs"]
mod platform_stop;
#[path = "cli/plugin_state_init.rs"]
mod plugin_state_init;
#[path = "cli/plugin_trust.rs"]
mod plugin_trust;
#[path = "cli/private_runs.rs"]
mod private_runs;
#[path = "cli/product_releases.rs"]
mod product_releases;
#[path = "cli/resident.rs"]
mod resident;

#[path = "../../../../clients/agent-client-sdk/rust/src/resident/data_dir.rs"]
mod resident_data_dir;
#[path = "cli/revoke_plugin.rs"]
mod revoke_plugin;
#[path = "cli/sdk_serve.rs"]
pub(crate) mod sdk_serve;
#[path = "cli/service_definition.rs"]
mod service_definition;
#[path = "cli/service_manager.rs"]
mod service_manager;
#[path = "cli/session_recovery.rs"]
mod session_recovery;
#[path = "cli/settings_args.rs"]
mod settings_args;
#[path = "cli/shared_headless.rs"]
mod shared_headless;
#[cfg(test)]
#[path = "../tests/unit/cli/tests/wasi_cli.rs"]
mod wasi_cli_tests;
#[cfg(test)]
#[path = "../tests/unit/cli/tests/worker_memory_cli.rs"]
mod worker_memory_cli_tests;
#[cfg(test)]
#[path = "../tests/unit/cli/tests/worker_provider_cli.rs"]
mod worker_provider_cli_tests;

const DEFAULT_BIND: &str = "127.0.0.1:8765";
const USAGE: &str = "codeagent --data-dir <path> [--mcp-config <JSON-or-path>]... [--strict-mcp-config] [--bind <loopback:port>] [--inspector <port>] [--profile <yaml>] [--model-config <json> | --model-address <loopback:port> --model <id> [--model-streaming true]] [--wasm-memory <plugin@version>] [--wasm-text-tool <operation=plugin@version>] [--worker <plugin@version#sha256> | --worker-stateful <plugin@version#sha256> | --worker-stateful-text-tool <operation=plugin@version#sha256> | --worker-text-tool <operation=plugin@version#sha256> | --worker-stream-text-tool <operation=plugin@version#sha256> | --worker-provider <plugin@version#sha256> | --worker-memory <plugin@version#sha256> | --worker-executor <plugin@version#sha256>] [--windows-client-credentials] [--disable-update]";

/// Selected inspector port for this process; zero keeps the inspector disabled.
static INSPECTOR_PORT: AtomicU16 = AtomicU16::new(0);

/// Read the inspector address selected during process startup.
pub(crate) fn inspector_addr() -> Option<SocketAddr> {
    match INSPECTOR_PORT.load(Ordering::Relaxed) {
        0 => None,
        port => Some(SocketAddr::from((Ipv4Addr::LOCALHOST, port))),
    }
}

/// Record an inspector port supplied through the command line.
pub(crate) fn set_inspector_port(port: u16) -> io::Result<()> {
    if port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--inspector requires a port from 1 to 65535",
        ));
    }
    INSPECTOR_PORT.store(port, Ordering::Relaxed);
    Ok(())
}

/// Split `--inspector <port>` off before command dispatch.
///
/// The flag belongs to the Core process, not to the terminal client or a command
/// group, so it must be consumed before any command parser sees the remaining args.
fn parse_inspector(args: Vec<OsString>) -> io::Result<(Option<u16>, Vec<OsString>)> {
    let mut remaining = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    let mut selected = None;
    while let Some(arg) = args.next() {
        let text = arg.to_str();
        if matches!(text, Some("--")) {
            remaining.push(arg);
            remaining.extend(args);
            break;
        }
        let value = match text {
            Some("--inspector") => Some(args.next().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--inspector requires a port from 1 to 65535",
                )
            })?),
            Some(value) => value.strip_prefix("--inspector=").map(OsString::from),
            None => None,
        };
        if let Some(value) = value {
            if selected.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--inspector may be specified only once",
                ));
            }
            let port = value
                .to_str()
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|port| *port != 0)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--inspector requires a port from 1 to 65535",
                    )
                })?;
            selected = Some(port);
            continue;
        }
        remaining.push(arg);
    }
    Ok((selected, remaining))
}

/// Remove `--inspector <port>` and remember the selection for plugin startup.
fn extract_inspector(args: Vec<OsString>) -> io::Result<Vec<OsString>> {
    let (selected, remaining) = parse_inspector(args)?;
    if let Some(port) = selected {
        set_inspector_port(port)?;
    }
    Ok(remaining)
}

/// Compile-time build identity for release queries.
#[derive(Clone, Copy)]
pub struct BuildMetadata {
    /// Source revision of this build, if known.
    pub commit_id: Option<&'static str>,
    /// UTC build timestamp, if provided by the packager.
    pub build_time: Option<&'static str>,
}

impl Default for BuildMetadata {
    fn default() -> Self {
        // Existing distribution, login and feature-flag hosts use these keys.
        Self {
            commit_id: option_env!("CODEAGENT_BUILD_COMMIT"),
            build_time: option_env!("CODEAGENT_BUILD_TIME"),
        }
    }
}

#[derive(Clone, Default)]
struct CommandOptions {
    #[cfg(feature = "acp")]
    acp_connect: Option<acp::AcpConnect>,
    with_tui: bool,
    build: BuildMetadata,
    settings: std::sync::Arc<launch_settings::LaunchSettings>,
}

struct Options {
    data_dir: PathBuf,
    settings: launch_settings::LaunchSettings,
    mcp_startup: codeagent_plugin_mcp::McpStartup,
    /// `--acp`：把装配好的服务接到 IDE 的 stdio NDJSON（ACP 协议端）。
    acp: bool,
    #[cfg(feature = "acp")]
    acp_connect: Option<acp::AcpConnect>,
    #[cfg(feature = "acp")]
    acp_credentials: (Option<String>, Option<String>),
    bind: SocketAddr,
    /// Selected inspector HTTP port; `None` leaves the inspector disabled.
    inspector: Option<SocketAddr>,
    profile: Option<PathBuf>,
    model_provider: Option<(SocketAddr, String)>,
    model_config: Option<PathBuf>,
    model_streaming: bool,
    wasm_tools: Vec<WasiTextBinding>,
    wasm_memory: Option<WasiMemoryBinding>,
    worker: Option<WorkerBinding>,
    windows_client_credentials: bool,
    managed_service: bool,
    disable_update: bool,
    /// `--agent-teams` 或实验环境变量：注入 `team.enabled`。
    agent_teams: bool,
    /// `serve --token` 提供的 HTTP 令牌；为空时由启动流程决定。
    token: Option<zeroize::Zeroizing<String>>,
}

/// 在宿主 provider 之上固定一个 `team.enabled = true` 的覆盖层。
struct TeamFlagProvider {
    inner: Option<Arc<dyn FeatureFlagProvider>>,
}

impl FeatureFlagProvider for TeamFlagProvider {
    fn evaluate(&self, key: &str, attributes: &FeatureAttributes) -> Option<FeatureEvaluation> {
        if key == "team.enabled" {
            return Some(FeatureEvaluation::new(
                serde_json::Value::Bool(true),
                FeatureSource::Override(OverrideLevel::Process),
            ));
        }
        self.inner.as_ref()?.evaluate(key, attributes)
    }

    fn has_snapshot(&self) -> bool {
        true
    }

    fn refresh<'a>(&'a self, can_publish: &'a (dyn Fn() -> bool + Sync)) -> RefreshFuture<'a> {
        match &self.inner {
            Some(inner) => inner.refresh(can_publish),
            None => Box::pin(std::future::ready(RefreshOutcome::Retained)),
        }
    }
}

/// 命令行开关与环境变量任一为真即开启团队。
fn teams_enabled(flag: bool, env_value: Option<&str>) -> bool {
    flag || env_value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}
fn options(mut args: impl Iterator<Item = OsString>) -> io::Result<Option<Options>> {
    let mut data_dir = None;
    let mut mcp_startup = codeagent_plugin_mcp::McpStartup::default();
    let mut bind = DEFAULT_BIND.parse().expect("valid default address");
    let mut inspector = inspector_addr();
    let mut bind_explicit = false;
    let mut profile = None;
    let mut model_address: Option<SocketAddr> = None;
    let mut model_name = None;
    let mut model_config = None;
    let mut model_streaming = None;
    let mut wasm_tools = Vec::<WasiTextBinding>::new();
    let mut wasm_memory = None;
    let mut worker = None;
    let mut windows_client_credentials = false;
    let mut managed_service = false;
    let mut disable_update = false;
    let mut acp = false;
    let mut agent_teams = false;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--data-dir") => data_dir = args.next().map(PathBuf::from),
            Some("--strict-mcp-config") => mcp_startup.set_strict(),
            Some("--mcp-config") => {
                let input = args
                    .next()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "--mcp-config requires JSON or a file path",
                        )
                    })?;
                let (document, directory) = read_mcp_config(&input)?;
                mcp_startup.add_document(&document, directory.as_deref())?;
            }
            Some("--acp") => {
                if !cfg!(feature = "acp") {
                    return Err(io::Error::other("ACP is disabled in this build"));
                }
                acp = true;
            }
            Some("--disable-update") => disable_update = true,
            Some("--agent-teams") => agent_teams = true,
            Some("--profile") => {
                let path = args
                    .next()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?;
                profile = Some(PathBuf::from(path));
            }
            Some("--bind") => {
                bind = args
                    .next()
                    .and_then(|addr| addr.to_str()?.parse().ok())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?;
                bind_explicit = true;
            }
            Some("--inspector") => {
                let port = args
                    .next()
                    .and_then(|value| value.to_str()?.parse::<u16>().ok())
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "--inspector requires a port from 1 to 65535",
                        )
                    })?;
                set_inspector_port(port)?;
                inspector = inspector_addr();
            }
            Some("--model-address") => {
                model_address = Some(
                    args.next()
                        .and_then(|addr| addr.to_str()?.parse().ok())
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?,
                );
            }
            Some("--model-config") if model_config.is_none() => {
                model_config = Some(
                    args.next()
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from)
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?,
                );
            }
            Some("--model") => {
                model_name = Some(
                    args.next()
                        .and_then(|value| value.into_string().ok())
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?,
                );
            }
            Some("--model-streaming") if model_streaming.is_none() => {
                model_streaming = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<bool>().ok())
                        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?,
                );
            }
            Some("--windows-client-credentials") if !windows_client_credentials => {
                windows_client_credentials = true;
            }
            Some("--wasm-text-tool") => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?;
                let binding = WasiTextBinding::parse(&value)?;
                if wasm_tools
                    .iter()
                    .any(|tool| tool.operation() == binding.operation())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "duplicate WASI text operation",
                    ));
                }
                wasm_tools.push(binding);
            }
            Some("--wasm-memory") if wasm_memory.is_none() => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?;
                wasm_memory = Some(WasiMemoryBinding::parse(&value)?);
            }
            Some(
                flag @ ("--worker"
                | "--worker-stateful"
                | "--worker-stateful-text-tool"
                | "--worker-text-tool"
                | "--worker-stream-text-tool"
                | "--worker-provider"
                | "--worker-memory"
                | "--worker-executor"),
            ) if worker.is_none() => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))?;
                worker = Some(parse_worker_binding(flag, &value)?);
            }
            Some("--managed-service") if !managed_service => managed_service = true,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
        }
    }
    if let Some(worker) = &worker
        && wasm_tools.iter().any(|route: &WasiTextBinding| {
            route.plugin_id() == worker.plugin_id() || Some(route.operation()) == worker.operation()
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Worker and WASI routes must use distinct plugin identities and operations",
        ));
    }
    let data_dir = data_dir.filter(|path| !path.as_os_str().is_empty());
    // `--acp` 由 IDE 拉起，沿用 serve 模式的数据目录缺省（环境变量或平台目录）。
    let data_dir = match data_dir {
        Some(path) => path,
        None if acp => resident_data_dir::default_data_dir()?,
        None => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE));
        }
    };
    // IDE 可能并行拉起多个 ACP 进程，缺省监听改用随机回环端口；显式 --bind 优先。
    if acp && !bind_explicit {
        bind = "127.0.0.1:0"
            .parse()
            .expect("valid loopback address with an ephemeral port");
    }
    let model_provider = match (model_address, model_name) {
        (Some(address), Some(model)) => Some((address, model)),
        (None, None) => None,
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
    };
    let model_streaming = model_streaming.unwrap_or(false);
    if model_config.is_some()
        && (model_provider.is_some()
            || model_streaming
            || managed_service
            || worker.is_some()
            || wasm_memory.is_some()
            || !wasm_tools.is_empty())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "model-config requires a standalone launch without loopback, Worker or WASI model options",
        ));
    }
    if model_streaming && model_provider.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "model streaming requires a configured loopback Provider",
        ));
    }
    if let Some(memory) = &wasm_memory
        && (model_provider.is_none()
            || wasm_tools
                .iter()
                .any(|route| route.plugin_id() == memory.plugin_id())
            || worker
                .as_ref()
                .is_some_and(|route| route.plugin_id() == memory.plugin_id()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "WASI memory requires a loopback model and a distinct plugin identity",
        ));
    }
    if worker.as_ref().is_some_and(WorkerBinding::is_provider)
        && (model_provider.is_some() || !wasm_tools.is_empty())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Worker Provider requires a single read-only model configuration",
        ));
    }
    if worker.as_ref().is_some_and(WorkerBinding::is_memory)
        && (wasm_memory.is_some()
            || model_provider
                .as_ref()
                .is_none_or(|(address, _)| !address.ip().is_loopback() || address.port() == 0))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Worker Memory requires a configured loopback model and exclusive memory ranking",
        ));
    }
    Ok(Some(Options {
        #[cfg(feature = "acp")]
        acp_connect: None,
        #[cfg(feature = "acp")]
        acp_credentials: Default::default(),
        data_dir,
        settings: Default::default(),
        mcp_startup,
        acp,
        agent_teams: agent_teams
            || env::var("CODEAGENT3_EXPERIMENTAL_AGENT_TEAMS")
                .ok()
                .is_some_and(|value| {
                    matches!(
                        value.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                }),
        bind,
        inspector,
        profile,
        model_provider,
        model_config,
        model_streaming,
        wasm_tools,
        wasm_memory,
        worker,
        windows_client_credentials,
        managed_service,
        disable_update,
        token: None,
    }))
}

fn read_mcp_config(input: &std::ffi::OsStr) -> io::Result<(String, Option<PathBuf>)> {
    use std::io::Read as _;
    const MAX_BYTES: u64 = 1024 * 1024;
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid MCP configuration input",
        )
    };
    if let Some(text) = input
        .to_str()
        .filter(|value| value.trim_start().starts_with('{'))
    {
        return if text.len() as u64 <= MAX_BYTES {
            Ok((text.to_owned(), None))
        } else {
            Err(invalid())
        };
    }
    let path = std::path::Path::new(input);
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(invalid());
    }
    let file = std::fs::File::open(path).map_err(|_| invalid())?;
    let mut text = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| invalid())?;
    if text.len() as u64 > MAX_BYTES {
        Err(invalid())
    } else {
        Ok((text, path.parent().map(std::path::Path::to_path_buf)))
    }
}

#[cfg(test)]
#[path = "../tests/unit/cli/tests/mcp_config.rs"]
mod mcp_config_tests;

fn parse_worker_binding(flag: &str, value: &str) -> io::Result<WorkerBinding> {
    Ok(match flag {
        "--worker" => WorkerBinding::parse(value)?,
        "--worker-stateful" => WorkerBinding::parse_stateful_control(value)?,
        "--worker-stateful-text-tool" => WorkerBinding::parse_stateful_text_tool(value)?,
        "--worker-text-tool" => WorkerBinding::parse_text_tool(value)?,
        "--worker-stream-text-tool" => WorkerBinding::parse_stream_text_tool(value)?,
        "--worker-memory" => WorkerBinding::parse_memory(value)?,
        "--worker-executor" => WorkerBinding::parse_executor(value)?,
        _ => WorkerBinding::parse_provider(value)?,
    })
}

fn validate_memory_profile(
    profile: &Profile,
    wasm_memory: Option<&WasiMemoryBinding>,
    worker: Option<&WorkerBinding>,
) -> io::Result<()> {
    if profile.runtime.memory_retrieval_enabled {
        return Ok(());
    }
    let message = if wasm_memory.is_some() {
        "WASI memory requires runtime.memory_retrieval_enabled"
    } else if worker.is_some_and(WorkerBinding::is_memory) {
        "Worker Memory requires runtime.memory_retrieval_enabled"
    } else {
        return Ok(());
    };
    Err(io::Error::new(io::ErrorKind::InvalidInput, message))
}

fn text_route_operations(
    artifact: bool,
    wasm: &[WasiTextBinding],
    worker: Option<&WorkerBinding>,
    model_configured: bool,
) -> io::Result<Vec<TextOperation>> {
    let mut operations = Vec::new();
    if artifact {
        operations.push(TextOperation::SaveArtifact);
    }
    operations.extend(wasm.iter().map(WasiTextBinding::operation));
    if let Some(operation) = worker.and_then(WorkerBinding::operation) {
        if operations.contains(&operation) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Worker text tool requires a unique operation",
            ));
        }
        operations.push(operation);
    }
    if !operations.is_empty() && !model_configured {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the selected tool requires a configured model",
        ));
    }
    Ok(operations)
}

async fn run(
    args: impl Iterator<Item = OsString>,
    feature_flags: Option<FeatureFlagStartupFactory>,
    command: CommandOptions,
) -> io::Result<()> {
    #[cfg(feature = "acp")]
    let connect = command.acp_connect;
    let build = command.build;
    let mut args = args.peekable();
    let command = codeagent_plugin_cli_integration::classify(args.peek().map(OsString::as_os_str));
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::BuiltinPersistence {
        args.next();
        return builtin_persistence::run(args);
    }
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::BuiltinPlugin {
        args.next();
        return builtin_persistence::run_plugin(args);
    }
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::InstallPlugin {
        args.next();
        return install_plugin::run(args);
    }
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::RevokePlugin {
        args.next();
        return revoke_plugin::run(args);
    }
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::ConfirmSessionRecovery {
        args.next();
        return session_recovery::run(args);
    }
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::PluginStateInit {
        args.next();
        return plugin_state_init::run(args);
    }
    if command == core_contracts::runtime_diagnostics::CoreCliCommand::ServiceDefinition {
        args.next();
        return service_definition::run(args);
    }
    if let Some(action) = args
        .peek()
        .and_then(|arg| service_manager::parse_action(arg))
    {
        args.next();
        return service_manager::run(action, args);
    }
    if args.peek().is_some_and(|arg| {
        matches!(
            arg.to_str(),
            Some("resident-connect" | "resident-refresh" | "resident-stop")
        )
    }) {
        let command = args.next().expect("matched command");
        return service_manager::resident::run(&command, args);
    }
    let resident_mode = args.peek().is_some_and(|arg| arg == "resident-run");
    if resident_mode {
        args.next();
    }
    let sdk_mode = args.peek().is_some_and(|arg| arg == "serve");
    let parsed = if sdk_mode {
        args.next();
        sdk_serve::options(args)?
    } else {
        options(args)?
    };
    let Some(options) = parsed else {
        print_usage(sdk_mode);
        return Ok(());
    };
    #[cfg(feature = "acp")]
    let options = Options {
        acp_connect: connect,
        ..options
    };
    run_service(
        options,
        sdk_mode.then_some(sdk_serve::Ready::Stdout),
        resident_mode,
        feature_flags,
        None,
        build,
    )
    .await
}

fn print_usage(sdk_mode: bool) {
    if !sdk_mode {
        println!("{USAGE}");
        #[cfg(feature = "acp")]
        println!(
            "codeagent (--acp | acp) [--permission-mode <mode>] [--allow-dangerously-skip-permissions] [--add-dir <dir>]... [--plugin-dir <dir>]... [--disabled-mcp-servers <list>] [--mcp-config <JSON-or-path>]... [--strict-mcp-config] [--appId <id>] [--apiKey <key>]"
        );
    }
    println!("{}", sdk_serve::USAGE);
    if sdk_mode {
        return;
    }
    println!("{}", builtin_persistence::USAGE);
    println!("{}", builtin_persistence::PLUGIN_USAGE);
    println!("{}", install_plugin::USAGE);
    println!("{}", revoke_plugin::USAGE);
    println!("{}", session_recovery::USAGE);
    println!("{}", service_definition::USAGE);
    println!("{}", service_manager::USAGE);
    println!("codeagent resident-stop [--data-dir <absolute-path>]");
}

async fn run_service(
    options: Options,
    sdk: Option<sdk_serve::Ready>,
    resident_mode: bool,
    feature_flags: Option<FeatureFlagStartupFactory>,
    headless: Option<headless::Hook>,
    build: BuildMetadata,
) -> io::Result<()> {
    let Options {
        #[cfg(feature = "acp")]
        acp_connect,
        #[cfg(feature = "acp")]
        acp_credentials,
        data_dir,
        settings,
        mcp_startup,
        acp,
        bind,
        inspector,
        profile,
        model_provider,
        model_config,
        model_streaming,
        wasm_tools,
        wasm_memory,
        worker,
        windows_client_credentials,
        managed_service,
        disable_update,
        agent_teams,
        token,
    } = options;
    let feature_flags = if agent_teams {
        feature_flags.map(|factory| {
            Box::new(move || {
                let mut startup = factory();
                startup.provider = Some(Arc::new(TeamFlagProvider {
                    inner: startup.provider.take(),
                }));
                startup
            }) as FeatureFlagStartupFactory
        })
    } else {
        feature_flags
    };
    // SDK children can inherit a flag document independently of their YAML
    // profile. A shared resident must never retain the first client's flags.
    let settings = if matches!(sdk, Some(sdk_serve::Ready::Stdout)) {
        launch_settings::LaunchSettings::inherited()
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?
    } else {
        settings
    };
    let sdk_mode = sdk.is_some();
    if mcp_startup.is_active() && (resident_mode || managed_service) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "MCP launch flags require a private Core instance",
        ));
    }
    let mut bind = bind;
    if resident_mode || managed_service {
        let status = codeagent_plugin_updates_and_operations::shared_host::status(&data_dir)?;
        if !status.control.desired_running {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared host explicitly stopped; use host start",
            ));
        }
        if let Some(expected) = status.control.endpoint {
            if bind.port() == 0 {
                bind = expected;
            } else if bind != expected {
                return Err(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    "shared host endpoint conflicts with durable control",
                ));
            }
        }
    }
    if resident_mode && (!bind.ip().is_loopback() || managed_service || sdk_mode) {
        return Err(io::Error::other("invalid resident listener mode"));
    }
    // ACP 由 IDE 直接拉起，只支持独立交互式启动形态。
    if acp && (resident_mode || managed_service || sdk_mode) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "--acp cannot combine with resident, managed or serve modes",
        ));
    }
    let session_root = data_dir.clone();
    #[cfg(feature = "acp")]
    let instance = acp
        .then(|| acp::instance::Instance::reserve(&data_dir))
        .transpose()?;
    #[cfg(feature = "acp")]
    let data_dir = instance
        .as_ref()
        .map_or(data_dir, |instance| instance.directory.clone());
    let release_query = product_releases::query_config(disable_update, build)?;
    // 托管服务启动后，由客户端查询准入裁决并提示回退。
    if !managed_service
        && let Some(config) = &release_query
        && let access = config.check_startup_access().await
        && !access.accessible
    {
        eprintln!(
            "当前版本 {} 不在您的灰度授权范围内，请回退到已获授权的稳定版本。",
            config.version
        );
        if let Some(version) = access.required_upgrade_version {
            eprintln!("可回退到版本 {}。", version.escape_debug());
        }
        if let Some(package) = access.rollback_package {
            eprintln!("下载地址 {}", package.download_url.escape_debug());
        }
        return Ok(());
    }
    let observability = if matches!(sdk, Some(sdk_serve::Ready::Terminal { .. })) {
        core_bootstrap_runtime::observability::Observability::for_terminal(&data_dir)?
    } else {
        core_bootstrap_runtime::observability::Observability::initialize()
    };
    #[cfg(not(windows))]
    if windows_client_credentials {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows client credentials require Windows",
        ));
    }
    let managed = managed_service
        .then(|| {
            let id = service_manager::identity(&service_manager::normalized_path(&data_dir)?);
            service_manager::launch::load(&id).map(|secrets| (id, secrets))
        })
        .transpose()
        .inspect_err(|_| {
            let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidCredential);
        })?;
    // 托管服务自行读取系统凭据，命令行手动启动仍支持受信任启动器传入。
    let bearer = if let Some(token) = token {
        // 调用方指定的令牌直接作为 HTTP Bearer 令牌，不进入日志。
        Ok(token)
    } else if managed.is_some() || sdk_mode || resident_mode || headless.is_some() || acp {
        service_manager::launch::bearer()
    } else {
        env::var("CODEAGENT_BEARER_TOKEN")
            .map(zeroize::Zeroizing::new)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CODEAGENT_BEARER_TOKEN is required",
                )
            })
    }
    .inspect_err(|_| {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidCredential);
    })?;
    let checkpoint_key = match &managed {
        Some((_, secrets)) => Ok(Some(secrets.checkpoint_key())),
        None => checkpoint_key::from_launcher(),
    }
    .inspect_err(|_| {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidCredential);
    })?;
    let mut profile = match profile {
        Some(path) => {
            let profile = std::fs::read_to_string(&path).and_then(|yaml| {
                Profile::from_yaml(&path.to_string_lossy(), &yaml).map_err(io::Error::other)
            });
            profile.map_err(|_| {
                let _ =
                    LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CodeAgent YAML profile is invalid",
                )
            })?
        }
        None => Profile::default(),
    };
    validate_memory_profile(&profile, wasm_memory.as_ref(), worker.as_ref()).inspect_err(|_| {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
    })?;
    let model_configured = model_provider.is_some() || (acp && model_config.is_some());
    if profile.runtime.artifact_tool_enabled && (checkpoint_key.is_none() || !model_configured) {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "artifact tool requires a configured model and an approval checkpoint key",
        ));
    }
    let operations = text_route_operations(
        profile.runtime.artifact_tool_enabled,
        &wasm_tools,
        worker.as_ref(),
        model_configured,
    )
    .inspect_err(|_| {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
    })?;
    let provider = model_provider
        .map(|(address, model)| {
            // 托管定义不携带密钥，由运行中的本机管理接口配置系统凭据；手动启动保留环境注入。
            let credential = if managed_service {
                None
            } else {
                match env::var("CODEAGENT_MODEL_TOKEN") {
                    Ok(value) => Some(value),
                    Err(env::VarError::NotPresent) => None,
                    Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
                }
            };
            LoopbackModelProvider::new(address, model, credential.as_deref())
                .map(|provider| {
                    let provider = provider.with_text_tools(operations);
                    // 托管和手动启动共用同一流式装配，旧端点可继续使用非流式协议。
                    if model_streaming {
                        provider.with_streaming()
                    } else {
                        provider
                    }
                })
                .map_err(io::Error::other)
        })
        .transpose()
        .inspect_err(|_| {
            let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
        })?;
    let custom_models = model_config
        .as_deref()
        .map(CustomModelConfig::load)
        .transpose()
        .inspect_err(|_| {
            let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
        })?;
    let trust = plugin_trust::build_keys().inspect_err(|_| {
        let _ = LocalService::record_failed_launch(&data_dir, ReasonCode::InvalidConfiguration);
    })?;
    #[cfg(not(windows))]
    let stop = platform_stop::register()?;
    #[cfg(windows)]
    let stop = match platform_stop::register() {
        Ok(console) => Some(console),
        // 登录任务可能没有控制台，此时仍使用受保护的排空事件。
        Err(_) if managed.is_some() || resident_mode => None,
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    let drain = managed
        .as_ref()
        .map(|(id, secret)| {
            service_manager::stop_event::DrainEvent::create(&secret.stop_name(id))
                .map(std::sync::Arc::new)
        })
        .transpose()?;
    #[cfg(windows)]
    let stop = {
        // 服务本身保留事件句柄直至排空完成，命令端据此等待退出。
        let drain = drain.clone();
        async move {
            let stop = async move {
                match stop {
                    Some(console) => console.await,
                    None => std::future::pending().await,
                }
            };
            if let Some(drain) = drain {
                tokio::select! {
                    () = drain.wait() => {}
                    () = stop => {}
                }
            } else {
                stop.await;
            }
        }
    };
    drop(managed);
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    let mut launchers = Vec::new();
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    let has_plugin_config = worker.is_some() || !wasm_tools.is_empty() || wasm_memory.is_some();
    let prepare_runtime = async |service: &mut LocalService| {
        service
            .configure_wasi(&wasm_tools, wasm_memory.as_ref())
            .await?;
        if let Some(binding) = worker {
            // Memory 使用受管 Worker 的精确包选版和健康检查。
            if binding.operation().is_some() || binding.is_provider() || binding.is_memory() {
                service
                    .attach_installed_online_worker(binding, &profile)
                    .await?;
            } else {
                service.attach_installed_worker(binding, &profile).await?;
            }
        }
        Ok(())
    };
    let prepare = |service: &LocalService| {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if windows_client_credentials || managed_service {
            if let Some(launcher) =
                launcher_credentials::LauncherCredentials::from_service(service)?
            {
                launcher.publish_initial()?;
                launchers.push(launcher);
            }
            if let Some(issuer) =
                launcher_credentials::LauncherCredentials::browser_bootstrap(service)?
            {
                issuer.publish_initial()?;
                launchers.push(issuer);
            }
            if managed_service
                && let Some(operator) =
                    launcher_credentials::LauncherCredentials::profile_operator(service)?
            {
                operator.publish_initial()?;
                launchers.push(operator);
            }
            if managed_service
                && profile.runtime.artifact_tool_enabled
                && let Some(operator) =
                    launcher_credentials::LauncherCredentials::approval_operator(service)?
            {
                operator.publish_initial()?;
                launchers.push(operator);
            }
            if managed_service
                && has_plugin_config
                && let Some(operator) =
                    launcher_credentials::LauncherCredentials::plugin_operator(service)?
            {
                operator.publish_initial()?;
                launchers.push(operator);
            }
        }
        Ok(())
    };
    let mut assembly = HostAssembly::default()
        .with_acp_session_root(acp.then(|| session_root.clone()))
        .with_package_trust(trust)
        .with_cli_settings(settings.startup, settings.path)
        .with_mcp_startup(mcp_startup)
        .with_launch(headless::launch_mode(headless.is_some()))
        .with_inspector_port(inspector.map(|addr| addr.port()));
    if let Some(feature_flags) = feature_flags {
        assembly = assembly.with_feature_flag_factory(feature_flags);
    }
    let request = AssemblyRequest::new(&data_dir, bind, bearer.as_str())
        .with_profile(profile.clone())
        .with_assembly(assembly);
    let mut service = Box::pin(request.open(prepare_runtime, prepare)).await?;
    if let Some(key) = checkpoint_key {
        service = service.with_checkpoint_key(key);
    }
    if managed_service {
        service = service
            .with_desktop_notifications()
            .with_managed_maintenance_credentials()
            .with_managed_plugin_emergency_credentials(|address, value, expiry| {
                agent_local_credentials::save_plugin_emergency_token(address, value, expiry)
                    .map_err(io::Error::other)
            });
    }
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    for launcher in launchers {
        service = service.with_launcher_credential_renewal(move || launcher.publish_initial());
    }
    let (mut service, resident_stop, publication) =
        if resident_mode || (managed_service && service.device_credentials().is_some()) {
            resident::prepare(service, &data_dir, managed_service)?
        } else {
            (service, None, None)
        };
    // `--acp`：把当前装配经 SDK 回环接到 IDE 的 stdio。会话结束即停机。
    #[cfg(feature = "acp")]
    let (acp_connection, acp_stopped) = if acp {
        let context = service.cordis_context();
        let token = bearer.as_str().to_owned();
        let address = service.local_addr();
        let version = option_env!("CODEAGENT3_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
        let (done, stopped) = tokio::sync::oneshot::channel::<()>();
        let connection = async move {
            acp::serve(
                context,
                address?,
                token,
                version,
                session_root,
                acp_credentials,
                acp_connect.ok_or_else(|| io::Error::other("ACP SDK binding missing"))?,
            )
            .await
        };
        let (draining, drain_started) = tokio::sync::oneshot::channel();
        (
            Some((Box::pin(connection), done, drain_started)),
            Some((stopped, draining)),
        )
    } else {
        (None, None)
    };
    let (abort_start, failed_start) = tokio::sync::oneshot::channel();
    let stop = async move {
        let stop = async move {
            tokio::select! { _ = failed_start => {}, () = stop => {} }
        };
        match resident_stop {
            Some(signal) => tokio::select! {()=signal.wait()=>{},()=stop=>{}},
            None => stop.await,
        }
    };
    #[cfg(feature = "acp")]
    let stop = async move {
        if let Some((stopped, draining)) = acp_stopped {
            tokio::select! { () = stop => {}, _ = stopped => {} }
            let _ = draining.send(());
        } else {
            stop.await;
        }
    };
    if let Some(config) = release_query {
        service = service.with_release_query(config);
    }
    let halted = match headless {
        Some(hook) => {
            // 无头模式只借用已装配的运行时提交一次对话，结束后由它触发停机。
            // 运行时在模型服务发布之后才挂载，因此这里只传上下文，运行前现取服务。
            let (halt, halted) = tokio::sync::oneshot::channel();
            let sessions = service.session_service()?;
            let context = service.cordis_context();
            tokio::spawn(headless::drive(sessions, context, hook, halt));
            Some(halted)
        }
        None => None,
    };
    let mut terminal_closed = None;
    let mut notify_terminal = None;
    if halted.is_some() {
        // 无头模式不输出监听地址，标准输出只留给命令结果。
    } else if let Some(sdk) = sdk {
        let output = match sdk {
            sdk_serve::Ready::Stdout => ReadyOutput::Stdout,
            sdk_serve::Ready::Terminal {
                ready,
                closed,
                stopping,
            } => {
                terminal_closed = Some(closed);
                notify_terminal = Some(stopping);
                ReadyOutput::Terminal(ready)
            }
        };
        service.enable_sdk_ready(output);
    } else if acp {
        // stdout 只承载 ACP 协议帧，监听地址转 stderr。
        eprintln!(
            "CodeAgent ACP listening on http://{}",
            service.local_addr()?
        );
    } else {
        println!("CodeAgent listening on http://{}", service.local_addr()?);
    }
    let stop = async move {
        match halted.or(terminal_closed) {
            Some(halted) => tokio::select! {
                () = stop => {}
                _ = halted => {}
            },
            None => stop.await,
        }
        // Close the client SSE connection before waiting for HTTP graceful shutdown.
        drop(notify_terminal);
    };
    observability.ready();
    let mut serve = Box::pin(service.drive_cli(custom_models, provider, stop, acp));
    if let Some(publication) = publication {
        tokio::select! {
            biased;
            result = &mut serve => return result,
            ready = publication.after_ready() => if let Err(error) = ready {
                let _ = abort_start.send(());
                serve.await?;
                return Err(error);
            }
        }
    }
    #[cfg(feature = "acp")]
    if let Some((connection, acp_done, drain_started)) = acp_connection {
        let result = tokio::select! {
            result = &mut serve => return result,
            result = connection => result,
            _ = drain_started => Ok(()),
        };
        let _ = acp_done.send(());
        // The private host exits even if a Core service never finishes draining.
        return result.and(acp::finish_shutdown(serve).await);
    }
    let result = serve.await;
    drop(abort_start);
    result
}

/// Dispatch default product commands and service arguments on the caller's runtime.
///
/// Pass arguments without the executable name. The caller owns diagnostics and
/// process exit handling for returned I/O errors. This entry does not select
/// an implicit TUI for empty arguments.
pub async fn dispatch(args: impl IntoIterator<Item = OsString>, version: &str) -> io::Result<u8> {
    let args = extract_inspector(args.into_iter().collect())?;
    if let Some(args) = host_command::arguments(&args) {
        let args = args.to_vec();
        return tokio::task::spawn_blocking(move || host_command::run(&args))
            .await
            .map_err(io::Error::other)?;
    }
    if let Some(code) = prepare_update_task(&args) {
        return Ok(code);
    }
    if let Some(version) = command_version(&args, Some(version), false) {
        return command_host::run(args, version, CommandOptions::default()).await;
    }
    run(args.into_iter(), None, CommandOptions::default())
        .await
        .map(|()| 0)
}

fn prepare_update_task(args: &[OsString]) -> Option<u8> {
    let (first, rest) = args.split_first()?;
    (first == "--prepare-update-task").then(|| product_releases::prepare_task(rest.iter().cloned()))
}

fn command_version<'a>(
    args: &[OsString],
    version: Option<&'a str>,
    with_tui: bool,
) -> Option<&'a str> {
    let version = version?;
    let Some(first) = args.first() else {
        return with_tui.then_some(version);
    };
    // The command framework parses text. Keep the raw serve entry for non-UTF-8 paths.
    if is_service_startup(first, with_tui)
        || (first == "serve" && args.iter().any(|arg| arg.to_str().is_none()))
    {
        return None;
    }
    Some(version)
}

fn is_service_startup(first: &std::ffi::OsStr, with_tui: bool) -> bool {
    use core_contracts::runtime_diagnostics::CoreCliCommand;

    // The product entry uses --model as an interactive option.
    (!with_tui && first == "--model")
        || first == "--acp"
        || codeagent_plugin_cli_integration::classify(Some(first)) != CoreCliCommand::Serve
        || matches!(
            first.to_str(),
            Some(
                "resident-connect"
                    | "resident-refresh"
                    | "resident-stop"
                    | "resident-run"
                    | "--disable-update"
                    | "--data-dir"
                    | "--mcp-config"
                    | "--strict-mcp-config"
                    | "--bind"
                    | "--profile"
                    | "--model-address"
                    | "--model-config"
                    | "--model-streaming"
                    | "--wasm-memory"
                    | "--wasm-text-tool"
                    | "--worker"
                    | "--worker-stateful"
                    | "--worker-stateful-text-tool"
                    | "--worker-text-tool"
                    | "--worker-stream-text-tool"
                    | "--worker-provider"
                    | "--worker-memory"
                    | "--worker-executor"
                    | "--windows-client-credentials"
                    | "--managed-service"
            )
        )
}

#[cfg(test)]
#[path = "../tests/unit/cli/tests/agent_teams.rs"]
mod agent_teams_tests;
