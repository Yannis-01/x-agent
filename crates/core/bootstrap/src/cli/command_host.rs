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
use codeagent_plugin_cli_permission_commands::{
    Behavior, ModeInfo, PLUGIN_ID as PERMISSION_PLUGIN_ID, PermissionBackend,
    PermissionCommandGroupPlugin, PermissionHostPlugin, PermissionReply, PermissionRequest,
    PermissionRun, PermissionService, RuleItem, RuleOrigin,
};
use codeagent_plugin_cli_serve_commands::{
    PLUGIN_ID as SERVE_PLUGIN_ID, ServeCommandGroupPlugin, ServerLaunch, ServerLaunchBackend,
    ServerLaunchPlugin, ServerLaunchService, ServerRun,
};
use codeagent_plugin_cli_tui_commands::{PLUGIN_ID as TUI_PLUGIN_ID, TuiCommandGroupPlugin};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use codeagent_plugin_permission::{
    PermissionConfig, PermissionEvaluatePlugin,
    contracts::{
        permission::{ListAvailablePermissionModes, ListAvailablePermissionModesQuery},
        permission_rules::{
            AddPermissionRuleRequest, DeletePermissionRuleRequest, EditPermissionRules,
            ListPermissionRulesQuery, PermissionRuleSource, PermissionRuleValue, RuleBehavior,
        },
        services::{
            permission::ListAvailablePermissionModesService,
            permission_rules::EditPermissionRulesService,
        },
    },
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use cordis_rs::FiberState;
use core_contracts::PluginId;

use super::{platform_login, sdk_serve};
use crate::{
    platform_login::{PlatformLoginExtension, take_extension, with_extension},
    service::builtin_runtime::BuiltinRuntime,
};

const INTERRUPT_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
#[path = "../../tests/unit/cli/tests/command_host.rs"]
mod tests;

#[derive(Clone, Copy)]
pub(super) struct Config<'a> {
    pub(super) version: &'a str,
    pub(super) enable_tui: bool,
}

pub(super) async fn run(args: Vec<OsString>, config: Config<'_>) -> io::Result<u8> {
    let mut runtime = BuiltinRuntime::new();
    let draining = Arc::new(AtomicBool::new(false));
    let login = platform_login::LoginInterruption::new();
    let (exit, requests) = AppExit::channel();
    let (ready, state) = ReadyController::channel();
    let host = CmdlineHostConfig::new(args, exit, state);
    let result = async {
        Box::pin(assemble(
            &mut runtime,
            host,
            config,
            draining.clone(),
            &login,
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
    result
}

async fn assemble(
    runtime: &mut BuiltinRuntime,
    host: CmdlineHostConfig,
    config: Config<'_>,
    draining: Arc<AtomicBool>,
    login: &platform_login::LoginInterruption,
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
    runtime
        .mount_service::<_, ServerLaunchService>(
            ServerLaunchPlugin,
            Arc::new(Launcher {
                draining,
                extension: extension.clone(),
            }) as Arc<dyn ServerLaunchBackend>,
        )
        .await?;
    let serve = PluginId::from(SERVE_PLUGIN_ID);
    runtime
        .mount(serve.clone(), ServeCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&serve).await? != Some(FiberState::Active) {
        return Err(io::Error::other("CLI serve command group did not activate"));
    }
    if config.enable_tui {
        let tui = PluginId::from(TUI_PLUGIN_ID);
        runtime
            .mount(tui.clone(), TuiCommandGroupPlugin, ())
            .await?;
        if runtime.settled_state(&tui).await? != Some(FiberState::Active) {
            return Err(io::Error::other("CLI TUI command group did not activate"));
        }
    }
    // 权限命令读写配置文件：先挂配置插件，权限插件才会发布规则增删查服务。
    let settings = SettingsPaths::from_env().map_err(io::Error::other)?;
    runtime
        .mount_service::<_, SettingsProvider>(
            SettingsPlugin,
            Arc::new(SettingsEngine::new(settings)),
        )
        .await?;
    runtime
        .mount_service::<_, EditPermissionRulesService>(
            PermissionEvaluatePlugin,
            PermissionConfig::default(),
        )
        .await?;
    let context = runtime.context();
    runtime
        .mount_service::<_, PermissionService>(
            PermissionHostPlugin,
            Arc::new(PermissionCommands(context)) as Arc<dyn PermissionBackend>,
        )
        .await?;
    let permission = PluginId::from(PERMISSION_PLUGIN_ID);
    runtime
        .mount(permission.clone(), PermissionCommandGroupPlugin, ())
        .await?;
    if runtime.settled_state(&permission).await? != Some(FiberState::Active) {
        return Err(io::Error::other(
            "CLI permission command group did not activate",
        ));
    }
    let id = PluginId::from(PLUGIN_ID);
    runtime
        .mount(
            id.clone(),
            FlagCommandGroupPlugin,
            FlagGroupConfig::new("CodeAgent", config.version),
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
}

impl ServerLaunchBackend for Launcher {
    fn launch(&self, request: ServerLaunch) -> ServerRun {
        let draining = self.draining.clone();
        let extension = self.extension.clone();
        Box::pin(async move {
            let options = sdk_serve::launch_options(request)?;
            // 与旧 `serve` 入口相同：启动新服务，并在监听后写出就绪行。
            draining.store(true, Ordering::SeqCst);
            // 命令框架入口不装配特性开关提供者，与 main_with_commands 的行为一致。
            let served =
                with_extension(extension, super::run_service(options, true, false, None)).await;
            draining.store(false, Ordering::SeqCst);
            served
        })
    }
}

/// Answers the `permission` commands through the services the permission plugin publishes.
struct PermissionCommands(cordis_rs::Context);

impl PermissionBackend for PermissionCommands {
    fn execute(&self, request: PermissionRequest) -> PermissionRun {
        let context = self.0.clone();
        Box::pin(async move {
            match request {
                PermissionRequest::Modes {
                    session_id,
                    directory,
                } => {
                    let modes = context
                        .get::<ListAvailablePermissionModesService>()
                        .map_err(io::Error::other)?
                        .call_async(|service, _| async move {
                            service
                                .list_available_permission_modes(
                                    ListAvailablePermissionModesQuery {
                                        session_id,
                                        directory,
                                        workspace: None,
                                    },
                                )
                                .await
                        })
                        .await
                        .map_err(io::Error::other)?
                        .map_err(permission_error)?;
                    Ok(PermissionReply::Modes {
                        modes: modes
                            .modes
                            .into_iter()
                            .map(|mode| ModeInfo {
                                mode: mode.mode,
                                label: mode.label,
                            })
                            .collect(),
                    })
                }
                PermissionRequest::Rules {
                    directory,
                    behavior,
                } => {
                    let items = context
                        .get::<EditPermissionRulesService>()
                        .map_err(io::Error::other)?
                        .call_async(|service, _| async move {
                            service
                                .list_permission_rules(ListPermissionRulesQuery {
                                    behavior: behavior.map(rule_behavior),
                                    directory,
                                    workspace: None,
                                })
                                .await
                        })
                        .await
                        .map_err(io::Error::other)?
                        .map_err(permission_error)?;
                    Ok(PermissionReply::Rules {
                        rules: items.iter().map(rule_item).collect(),
                    })
                }
                PermissionRequest::AddRule {
                    origin,
                    rule,
                    directory,
                } => {
                    let receipt = context
                        .get::<EditPermissionRulesService>()
                        .map_err(io::Error::other)?
                        .call_async(|service, _| async move {
                            service
                                .add_permission_rule(AddPermissionRuleRequest {
                                    source: rule_source(origin),
                                    behavior: rule_behavior(rule.behavior),
                                    rule_value: PermissionRuleValue {
                                        tool_name: rule.tool.clone(),
                                        rule_content: rule.content.clone(),
                                    },
                                    directory,
                                    workspace: None,
                                })
                                .await
                        })
                        .await
                        .map_err(io::Error::other)?
                        .map_err(permission_error)?;
                    Ok(PermissionReply::Added {
                        rule: rule_item(&receipt.rule),
                    })
                }
                PermissionRequest::DeleteRule {
                    origin,
                    rule,
                    directory,
                } => {
                    let raw_rule = rule.raw();
                    let requested_rule = raw_rule.clone();
                    context
                        .get::<EditPermissionRulesService>()
                        .map_err(io::Error::other)?
                        .call_async(|service, _| async move {
                            service
                                .delete_permission_rule(DeletePermissionRuleRequest {
                                    source: rule_source(origin),
                                    behavior: rule_behavior(rule.behavior),
                                    raw_rule_string: requested_rule,
                                    directory,
                                    workspace: None,
                                })
                                .await
                        })
                        .await
                        .map_err(io::Error::other)?
                        .map_err(permission_error)?;
                    Ok(PermissionReply::Deleted { raw_rule })
                }
            }
        })
    }
}

fn rule_behavior(behavior: Behavior) -> RuleBehavior {
    match behavior {
        Behavior::Allow => RuleBehavior::Allow,
        Behavior::Deny => RuleBehavior::Deny,
        Behavior::Ask => RuleBehavior::Ask,
    }
}

fn rule_source(origin: RuleOrigin) -> PermissionRuleSource {
    match origin {
        RuleOrigin::User => PermissionRuleSource::UserSettings,
        RuleOrigin::Project => PermissionRuleSource::ProjectSettings,
        RuleOrigin::Local => PermissionRuleSource::LocalSettings,
    }
}

fn rule_item(
    item: &codeagent_plugin_permission::contracts::permission_rules::PermissionRuleItem,
) -> RuleItem {
    RuleItem {
        source: item.source.clone(),
        behavior: match item.rule_behavior {
            RuleBehavior::Allow => Behavior::Allow,
            RuleBehavior::Deny => Behavior::Deny,
            RuleBehavior::Ask => Behavior::Ask,
        },
        raw_rule: item.raw_rule_string.clone(),
        editable: item.editable,
    }
}

fn permission_error(
    error: codeagent_plugin_permission::contracts::permission::PermissionError,
) -> io::Error {
    io::Error::other(error.to_string())
}
