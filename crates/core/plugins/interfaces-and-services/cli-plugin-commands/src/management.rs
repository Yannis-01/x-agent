//! The plugin management commands: list, detail, install, uninstall, enable,
//! disable, and the marketplace subcommands.

use cmdline_contracts::{ArgumentError, CommandError, CommandIntent, CommandResult, CommandSpec};
use plugin_management_contracts::{
    AddMarketplaceRequest, EnabledReport, InstallReport, InstalledPlugin, MarketplaceSummary,
    PluginDetail, PluginListFilter, PluginScope, RemoveRequest, SetEnabledRequest,
};
use serde_json::{Value, json};

use super::PluginManagementLease;

pub(crate) const LIST: &str = "plugin.list";
pub(crate) const DETAIL: &str = "plugin.detail";
pub(crate) const INSTALL: &str = "plugin.install";
pub(crate) const UNINSTALL: &str = "plugin.uninstall";
pub(crate) const ENABLE: &str = "plugin.enable";
pub(crate) const DISABLE: &str = "plugin.disable";
pub(crate) const MARKETPLACE: &str = "plugin.marketplace";

const PLUGIN: &str = "plugin";
const SCOPE: &str = "scope";
const KEEP_DATA: &str = "keep-data";
const BUILTIN: &str = "builtin";
const ENABLED: &str = "enabled";
const DISABLED: &str = "disabled";
const SEARCH: &str = "search";
const OPERATION: &str = "operation";
const OPERAND: &str = "operand";
const JSON: &str = "json";

/// Declares every plugin management subcommand.
pub(crate) fn specs() -> Vec<CommandSpec> {
    vec![
        subcommand(LIST, &["plugin", "list"], "List installed plugins", &[], &[
            value_option(SCOPE, "Only list plugins in user, project or local scope", true),
            value_option(BUILTIN, "Only list built-in plugins", false),
            value_option(ENABLED, "Only list enabled plugins", false),
            value_option(DISABLED, "Only list disabled plugins", false),
            value_option(SEARCH, "Match plugin names and identifiers", true),
            value_option(JSON, "Print JSON instead of human-readable text", false),
        ]),
        subcommand(
            DETAIL,
            &["plugin", "detail"],
            "Show one plugin's manifest, version and components",
            &[positional(PLUGIN, "Plugin identifier, name@marketplace")],
            &[value_option(SCOPE, "Which installation to describe", true)],
        ),
        subcommand(
            INSTALL,
            &["plugin", "install"],
            "Install a plugin from a marketplace",
            &[positional(PLUGIN, "Plugin identifier, name@marketplace")],
            &[value_option(SCOPE, "Installation scope: user, project or local", true)],
        ),
        subcommand(
            UNINSTALL,
            &["plugin", "uninstall"],
            "Uninstall a plugin",
            &[positional(PLUGIN, "Plugin identifier, name@marketplace")],
            &[
                value_option(SCOPE, "Installation scope: user, project or local", true),
                value_option(KEEP_DATA, "Keep the plugin's data directory", false),
            ],
        ),
        subcommand(
            ENABLE,
            &["plugin", "enable"],
            "Enable a plugin",
            &[positional(PLUGIN, "Plugin identifier, name@marketplace")],
            &[],
        ),
        subcommand(
            DISABLE,
            &["plugin", "disable"],
            "Disable a plugin",
            &[positional(PLUGIN, "Plugin identifier, name@marketplace")],
            &[],
        ),
        subcommand(
            MARKETPLACE,
            &["plugin", "marketplace"],
            "Manage marketplaces: list, add <source>, remove <name>, update [name]",
            &[
                positional(OPERATION, "list, add, remove or update"),
                optional(OPERAND, "source for add; marketplace name for remove or update"),
            ],
            &[value_option(JSON, "Print JSON instead of human-readable text", false)],
        ),
    ]
}

fn subcommand(
    id: &str,
    path: &[&str],
    description: &str,
    positionals: &[cmdline_contracts::PositionalSpec],
    options: &[cmdline_contracts::OptionSpec],
) -> CommandSpec {
    let mut spec = CommandSpec::subcommand(id, path, description).with_parent_alias("plugins");
    spec.positionals = positionals.to_vec();
    spec.options = options.to_vec();
    spec
}

fn positional(name: &str, description: &str) -> cmdline_contracts::PositionalSpec {
    cmdline_contracts::PositionalSpec {
        name: name.into(),
        description: description.into(),
        required: true,
    }
}

fn optional(name: &str, description: &str) -> cmdline_contracts::PositionalSpec {
    cmdline_contracts::PositionalSpec {
        name: name.into(),
        description: description.into(),
        required: false,
    }
}

fn value_option(name: &str, description: &str, takes_value: bool) -> cmdline_contracts::OptionSpec {
    cmdline_contracts::OptionSpec {
        name: name.into(),
        description: description.into(),
        takes_value,
    }
}

/// Validates the normalized intent of a management command.
pub(crate) fn validate(intent: &CommandIntent) -> Result<(), ArgumentError> {
    if is_management(intent) {
        if requires_plugin(intent) && plugin_id(intent).is_none() {
            return Err(ArgumentError("a plugin identifier is required".into()));
        }
        if let Some(scope) = text(intent, SCOPE) {
            match PluginScope::parse(&scope) {
                Some(scope) if scope.is_installable() => {}
                _ => return Err(ArgumentError("scope must be user, project or local".into())),
            }
        }
        if intent.id == MARKETPLACE {
            match operation(intent).as_deref() {
                Some("list") => {}
                Some("add") | Some("remove") if operand(intent).is_some() => {}
                Some("add") => {
                    return Err(ArgumentError("a marketplace source is required".into()));
                }
                Some("remove") => {
                    return Err(ArgumentError("a marketplace name is required".into()));
                }
                Some("update") => {}
                _ => return Err(ArgumentError("marketplace operation must be list, add, remove or update".into())),
            }
        }
    }
    Ok(())
}

fn is_management(intent: &CommandIntent) -> bool {
    matches!(
        intent.id.as_str(),
        LIST | DETAIL | INSTALL | UNINSTALL | ENABLE | DISABLE | MARKETPLACE
    )
}

fn requires_plugin(intent: &CommandIntent) -> bool {
    matches!(intent.id.as_str(), DETAIL | INSTALL | UNINSTALL | ENABLE | DISABLE)
}

fn operation(intent: &CommandIntent) -> Option<String> {
    intent.positionals.get(OPERATION).cloned()
}

fn operand(intent: &CommandIntent) -> Option<String> {
    intent.positionals.get(OPERAND).cloned()
}

/// Runs a management command through the host-mounted service.
pub(crate) async fn execute(
    lease: &PluginManagementLease,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let service = lease.service();
    match intent.id.as_str() {
        LIST => list(service, intent).await,
        DETAIL => detail(service, intent).await,
        INSTALL => install(service, intent).await,
        UNINSTALL => uninstall(service, intent).await,
        ENABLE | DISABLE => set_enabled(service, intent, intent.id == ENABLE).await,
        MARKETPLACE => marketplace(service, intent).await,
        _ => Err(CommandError("unknown plugin management command".into())),
    }
}

fn text(intent: &CommandIntent, name: &str) -> Option<String> {
    match intent.options.get(name) {
        Some(cmdline_contracts::OptionValue::Text(value)) => Some(value.clone()),
        _ => None,
    }
}

fn present(intent: &CommandIntent, name: &str) -> bool {
    intent.options.contains_key(name)
}

fn plugin_id(intent: &CommandIntent) -> Option<String> {
    intent.positionals.get(PLUGIN).cloned()
}

fn scope(intent: &CommandIntent) -> Option<PluginScope> {
    text(intent, SCOPE).and_then(|value| PluginScope::parse(&value))
}

fn scope_or_user(intent: &CommandIntent) -> PluginScope {
    scope(intent).unwrap_or(PluginScope::User)
}

async fn list(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let filter = PluginListFilter {
        search: text(intent, SEARCH),
        scope: scope(intent),
        status: match (present(intent, ENABLED), present(intent, DISABLED)) {
            (true, false) => Some(plugin_management_contracts::PluginStatus::Enabled),
            (false, true) => Some(plugin_management_contracts::PluginStatus::Disabled),
            _ => None,
        },
        builtin: present(intent, BUILTIN).then_some(true),
    };
    let plugins = service
        .list(None, &filter)
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let rows = plugins.iter().map(installed_json).collect::<Vec<_>>();
    let mut display = String::new();
    for plugin in &plugins {
        display.push_str(&format!(
            "{}  {}  {}  {}{}\n",
            plugin.id,
            plugin.version,
            plugin.scope.as_str(),
            if plugin.enabled { "enabled" } else { "disabled" },
            if plugin.is_builtin { "  builtin" } else { "" }
        ));
    }
    Ok(result(intent, json!({ "plugins": rows }), display))
}

async fn detail(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let id = plugin_id(intent).ok_or_else(|| CommandError("a plugin identifier is required".into()))?;
    let detail = service
        .detail(&id, scope(intent), None)
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let data = detail_json(&detail);
    let display = format!(
        "{} {} ({})\n{}\ncomponents: skills={} commands={} agents={} mcp={}\n",
        detail.installed.id,
        detail.installed.version,
        detail.installed.scope.as_str(),
        detail.description.as_deref().unwrap_or("no description"),
        detail.components.skills.len(),
        detail.components.commands.len(),
        detail.components.agents.len(),
        detail.components.mcp_servers.len(),
    );
    Ok(CommandResult::new(data, display))
}

async fn install(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let id = plugin_id(intent).ok_or_else(|| CommandError("a plugin identifier is required".into()))?;
    let (name, marketplace) = split_id(&id);
    let report = service
        .install(&plugin_management_contracts::InstallRequest {
            plugin_id: name,
            marketplace,
            version: None,
            scope: scope_or_user(intent),
            directory: None,
        })
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    Ok(install_result(&report))
}

async fn uninstall(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let id = plugin_id(intent).ok_or_else(|| CommandError("a plugin identifier is required".into()))?;
    let report = service
        .remove(&RemoveRequest {
            plugin_id: id,
            scope: scope(intent),
            keep_data: present(intent, KEEP_DATA),
            directory: None,
        })
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let data = json!({
        "id": report.id,
        "scope": report.scope.as_str(),
        "removed_path": report.removed_path.as_ref().map(|p| p.to_string_lossy()),
        "kept_data": report.kept_data,
    });
    let display = format!("Uninstalled {} ({})", report.id, report.scope.as_str());
    Ok(CommandResult::new(data, display))
}

async fn set_enabled(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
    enabled: bool,
) -> Result<CommandResult, CommandError> {
    let id = plugin_id(intent).ok_or_else(|| CommandError("a plugin identifier is required".into()))?;
    let report = service
        .set_enabled(&SetEnabledRequest {
            plugin_id: id,
            enabled,
            directory: None,
        })
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    Ok(enabled_result(&report))
}

async fn marketplaces(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let marketplaces = service
        .marketplaces()
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let rows = marketplaces.iter().map(marketplace_json).collect::<Vec<_>>();
    let mut display = String::new();
    for marketplace in &marketplaces {
        display.push_str(&format!(
            "{}  {}  auto-update={}\n",
            marketplace.name,
            marketplace.source.source,
            marketplace.auto_update
        ));
    }
    Ok(result(intent, json!({ "marketplaces": rows }), display))
}

async fn marketplace(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    match operation(intent).as_deref() {
        Some("list") => marketplaces(service, intent).await,
        Some("add") => add_marketplace(service, intent).await,
        Some("remove") => remove_marketplace(service, intent).await,
        Some("update") => update_marketplace(service, intent).await,
        _ => Err(CommandError("unknown marketplace operation".into())),
    }
}

async fn add_marketplace(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let source = operand(intent)
        .ok_or_else(|| CommandError("a marketplace source is required".into()))?;
    let added = service
        .add_marketplace(&AddMarketplaceRequest {
            source,
            directory: None,
        })
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let data = json!({
        "name": added.name,
        "already_materialized": added.already_materialized,
    });
    let display = format!(
        "Added marketplace {}{}",
        added.name,
        if added.already_materialized {
            " (already registered)"
        } else {
            ""
        }
    );
    Ok(CommandResult::new(data, display))
}

async fn remove_marketplace(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    let name = operand(intent)
        .ok_or_else(|| CommandError("a marketplace name is required".into()))?;
    let removed = service
        .remove_marketplace(&name)
        .await
        .map_err(|error| CommandError(error.to_string()))?;
    let data = json!({
        "name": removed.name,
        "removed_plugins": removed.removed_plugins,
    });
    let display = format!("Removed marketplace {}", removed.name);
    Ok(CommandResult::new(data, display))
}

async fn update_marketplace(
    service: &plugin_management_contracts::PluginManagementService,
    intent: &CommandIntent,
) -> Result<CommandResult, CommandError> {
    match operand(intent) {
        Some(name) => {
            let summary = service
                .refresh_marketplace(&name)
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            let display = format!("Updated marketplace {}", summary.name);
            Ok(CommandResult::new(marketplace_json(&summary), display))
        }
        None => {
            let marketplaces = service
                .marketplaces()
                .await
                .map_err(|error| CommandError(error.to_string()))?;
            let mut rows = Vec::new();
            let mut display = String::new();
            for marketplace in marketplaces {
                let summary = service
                    .refresh_marketplace(&marketplace.name)
                    .await
                    .map_err(|error| CommandError(error.to_string()))?;
                rows.push(marketplace_json(&summary));
                display.push_str(&format!("Updated marketplace {}\n", summary.name));
            }
            Ok(CommandResult::new(json!({ "marketplaces": rows }), display))
        }
    }
}

fn split_id(id: &str) -> (String, Option<String>) {
    match id.rsplit_once('@') {
        Some((name, marketplace)) if !name.is_empty() && !marketplace.is_empty() => {
            (name.to_owned(), Some(marketplace.to_owned()))
        }
        _ => (id.to_owned(), None),
    }
}

/// Text output stays human-readable unless `--json` asks for the data document.
fn result(intent: &CommandIntent, data: Value, display: String) -> CommandResult {
    match intent.options.get(JSON) {
        Some(cmdline_contracts::OptionValue::Present) => {
            let display = serde_json::to_string_pretty(&data).unwrap_or_default();
            CommandResult::new(data, display)
        }
        _ => CommandResult::new(data, display),
    }
}

fn installed_json(plugin: &InstalledPlugin) -> Value {
    json!({
        "id": plugin.id,
        "name": plugin.name,
        "marketplace": plugin.marketplace,
        "version": plugin.version,
        "scope": plugin.scope.as_str(),
        "enabled": plugin.enabled,
        "is_builtin": plugin.is_builtin,
        "install_path": plugin.install_path.to_string_lossy(),
        "installed_at": plugin.installed_at,
        "last_updated": plugin.last_updated,
        "errors": plugin.errors,
        "status": plugin.status,
    })
}

fn detail_json(detail: &PluginDetail) -> Value {
    let mut value = installed_json(&detail.installed);
    if let Some(object) = value.as_object_mut() {
        object.insert("description".into(), json!(detail.description));
        object.insert("author".into(), json!(detail.author));
        object.insert("git_commit_sha".into(), json!(detail.git_commit_sha));
        object.insert(
            "components".into(),
            json!({
                "skills": detail.components.skills,
                "hooks": detail.components.hooks,
                "mcp_servers": detail.components.mcp_servers,
                "commands": detail.components.commands,
                "agents": detail.components.agents,
                "output_styles": detail.components.output_styles,
                "workflows": detail.components.workflows,
            }),
        );
    }
    value
}

fn marketplace_json(marketplace: &MarketplaceSummary) -> Value {
    json!({
        "name": marketplace.name,
        "source": marketplace.source,
        "install_location": marketplace.install_location.to_string_lossy(),
        "last_updated": marketplace.last_updated,
        "auto_update": marketplace.auto_update,
    })
}

fn install_result(report: &InstallReport) -> CommandResult {
    let data = json!({
        "id": report.id,
        "version": report.version,
        "scope": report.scope.as_str(),
        "install_path": report.install_path.to_string_lossy(),
        "previous_version": report.previous_version,
    });
    let display = format!(
        "Installed {} {} ({})",
        report.id, report.version, report.scope.as_str()
    );
    CommandResult::new(data, display)
}

fn enabled_result(report: &EnabledReport) -> CommandResult {
    let data = json!({
        "id": report.id,
        "scope": report.scope.as_str(),
        "enabled": report.enabled,
        "reverse_dependents": report.reverse_dependents,
    });
    let display = format!(
        "{} {} ({})",
        if report.enabled { "Enabled" } else { "Disabled" },
        report.id,
        report.scope.as_str()
    );
    CommandResult::new(data, display)
}
