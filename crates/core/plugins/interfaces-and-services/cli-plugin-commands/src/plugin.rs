//! Cordis adapters: the host slot for package verification and the plugin command group.
use std::{convert::Infallible, io, sync::Arc};

use cmdline_contracts::{
    ArgumentError, CommandError, CommandFuture, CommandGroupBackend, CommandGroupService,
    CommandIntent, CommandRegistry, CommandResult, CommandSpec,
};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, Service};
use serde_json::json;

use crate::{
    PackageCheck, PluginCheckBackend, PluginCheckService, PluginManagementBackend,
    PluginManagementHost,
};

mod factory;
pub use factory::{Activation, Factory};

/// Cordis plugin identity of the command group.
pub const PLUGIN_CHECK_GROUP_ID: &str = crate::PLUGIN_ID;
const VALIDATE: &str = "plugin.validate";
const PACKAGE: &str = "package";

/// 插件包的大小上限，超过时不再读入内存。
const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Publishes the host's package verification for the plugin commands.
pub struct PluginCheckHostPlugin;

impl Plugin for PluginCheckHostPlugin {
    type Config = Arc<dyn PluginCheckBackend>;
    type Input = Arc<dyn PluginCheckBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PluginCheckService::NAME
    }

    fn prepare(&self, backend: Arc<dyn PluginCheckBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(PluginCheckService::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Publishes the host's on-demand plugin management mount.
pub struct PluginManagementHostPlugin;

impl Plugin for PluginManagementHostPlugin {
    type Config = Arc<dyn PluginManagementBackend>;
    type Input = Arc<dyn PluginManagementBackend>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        PluginManagementHost::NAME
    }

    fn prepare(&self, backend: Arc<dyn PluginManagementBackend>) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, backend: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::new(PluginManagementHost::shared(backend.clone())))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Registers the plugin commands; the design also spells the group as plugins.
pub struct PluginCommandGroupPlugin;

impl Plugin for PluginCommandGroupPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CommandRegistry>()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> io::Result<()> {
        let realm = ctx.context().new_realm::<CommandGroupService>();
        ctx.with_realm::<CommandGroupService>(realm)
            .map_err(io::Error::other)?
            .provide(Arc::new(CommandGroupService::new(PluginCommands)))
            .map_err(io::Error::other)?;
        let scope = ctx
            .new_resource_group("plugin-commands")
            .map_err(io::Error::other)?;
        let mut commands = vec![
            CommandSpec::subcommand(
                VALIDATE,
                &["plugin", "validate"],
                "Verify a signed plugin package without installing it",
            )
            .with_parent_alias("plugins")
            .with_positional(PACKAGE, "Path to the plugin package", true),
        ];
        commands.extend(crate::management::specs());
        ctx.get::<CommandRegistry>()
            .map_err(io::Error::other)?
            .call(|registry, _| registry.register_group(&scope, commands, realm))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }
}

/// Checks each invocation and sends it to the host's verification.
struct PluginCommands;

impl CommandGroupBackend for PluginCommands {
    fn validate(&self, intent: &CommandIntent) -> Result<(), ArgumentError> {
        match intent.id.as_str() {
            VALIDATE if package_path(intent).is_ok() => Ok(()),
            VALIDATE => Err(ArgumentError("a package path is required".into())),
            _ => crate::management::validate(intent),
        }
    }

    fn execute<'a>(&'a self, caller: &'a Context, intent: &'a CommandIntent) -> CommandFuture<'a> {
        Box::pin(async move {
            if intent.id != VALIDATE {
                return management(caller, intent).await;
            }
            let path = package_path(intent).map_err(|error| CommandError(error.0))?;
            let package = read_package(&path)?;
            let check = caller
                .lease_visible::<PluginCheckService>()
                .map_err(|_| unavailable())?
                .call_async(|service| service.verify(package))
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            Ok(result(&check))
        })
    }
}

async fn management(caller: &Context, intent: &CommandIntent) -> Result<cmdline_contracts::CommandResult, CommandError> {
    let lease = caller
        .lease_visible::<PluginManagementHost>()
        .map_err(|_| management_unavailable())?
        .call_async(|host| host.open())
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let result = crate::management::execute(&lease, intent).await;
    let closed = lease.close().await;
    result.and_then(|value| closed.map(|()| value).map_err(|error| CommandError(error.to_string())))
}

fn management_unavailable() -> CommandError {
    CommandError(
        "plugin management is unavailable because the host has not mounted it".into(),
    )
}

fn package_path(intent: &CommandIntent) -> Result<std::path::PathBuf, ArgumentError> {
    intent
        .positionals
        .get(PACKAGE)
        // 文件名可以合法地包含首尾空白，按用户给出的原样构造路径。
        .map(std::path::PathBuf::from)
        .filter(|path| !path.to_string_lossy().trim().is_empty())
        .ok_or_else(|| ArgumentError("a package path is required".into()))
}

fn unavailable() -> CommandError {
    CommandError(
        "plugin packages cannot be verified because the plugin manager is not loaded".into(),
    )
}

fn result(check: &PackageCheck) -> CommandResult {
    let data = serde_json::to_value(check).unwrap_or(json!(null));
    let display = format!(
        "OK  {} {}  ({}, published by {})",
        check.plugin_id, check.plugin_version, check.runtime_kind, check.publisher_id
    );
    CommandResult::new(data, display)
}

/// 读取插件包；先检查大小，读取时再限制字节数，防止检查后文件继续增长。
fn read_package(path: &std::path::Path) -> Result<Vec<u8>, CommandError> {
    use std::io::Read as _;
    let oversized = || {
        CommandError(format!(
            "{} exceeds the {} MiB package limit",
            path.display(),
            MAX_PACKAGE_BYTES / (1024 * 1024)
        ))
    };
    let file = std::fs::File::open(path)
        .map_err(|error| CommandError(format!("cannot read {}: {error}", path.display())))?;
    if file
        .metadata()
        .map_err(|error| CommandError(error.to_string()))?
        .len()
        > MAX_PACKAGE_BYTES
    {
        return Err(oversized());
    }
    let mut package = Vec::new();
    std::io::Read::take(file, MAX_PACKAGE_BYTES + 1)
        .read_to_end(&mut package)
        .map_err(|error| CommandError(format!("cannot read {}: {error}", path.display())))?;
    if package.len() as u64 > MAX_PACKAGE_BYTES {
        return Err(oversized());
    }
    Ok(package)
}
