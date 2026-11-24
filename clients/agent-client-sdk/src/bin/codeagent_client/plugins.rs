//! 运行时插件运维。确认提示只显示已安装包的版本和摘要。

use super::{CliResult, confirmed, print_json};
use agent_client_sdk::{ClientError, PluginAction, PluginChange, PluginOperator, PluginRuntime};
use std::{
    env,
    net::SocketAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

#[path = "plugins/emergency.rs"]
mod emergency;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    if let ["emergency-revoke", arguments @ ..] = args {
        return emergency::run(address, arguments).await;
    }
    let command = OperatorCommand::parse(args)?;
    let operator = match env::var("CODEAGENT_BEARER_TOKEN") {
        Ok(token) => {
            let token = Zeroizing::new(token);
            PluginOperator::from_token(address, &token)?
        }
        Err(env::VarError::NotPresent) => PluginOperator::from_system_credentials(address)?,
        Err(env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidToken.into()),
    };
    match command {
        OperatorCommand::Status(plugin_id) => print_json(&operator.runtime(plugin_id).await?),
        OperatorCommand::Change {
            plugin_id,
            request_id,
            key,
            target,
        } => {
            let runtime = operator.runtime(plugin_id).await?;
            if !runtime.supports_management() {
                return Err("此 Worker 由启动参数固定，只能查询运行状态。".into());
            }
            let (action, version, digest, prompt) = target.resolve(&runtime)?;
            let command = PluginChange {
                request_id: request_id.into(),
                idempotency_key: key.into(),
                expected_revision: runtime.revision,
                target_version: version.into(),
                package_sha256: digest.into(),
            };
            let confirmation = operator.prepare_change(plugin_id, action, &command).await?;
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let remaining = confirmation.expires_at_unix_seconds().saturating_sub(now);
            if remaining == 0 {
                return Err("Plugin confirmation expired.".into());
            }
            if confirmation.requires_state_migration() {
                eprintln!("此操作需要迁移插件状态。确认前请核对目标版本。");
            }
            eprintln!(
                "{prompt} {} {}（ZIP SHA-256 {}，当前修订 {}）？请在 {remaining} 秒内输入 yes 确认。",
                runtime.plugin_id,
                command.target_version,
                command.package_sha256,
                command.expected_revision,
            );
            if !confirmed()? {
                return Err("Plugin change confirmation declined.".into());
            }
            loop {
                match operator.confirm_change(&confirmation).await {
                    Ok(receipt) => return print_json(&receipt),
                    Err(error) if retryable(&error) => {
                        // 服务端可能已应用变更。重发原命令查询结果，避免生成新的操作。
                        eprintln!(
                            "{}。输入 yes 查询或重试原请求。",
                            error.to_string().escape_debug()
                        );
                        if !confirmed()? {
                            return Err(error.into());
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
}

enum OperatorCommand<'a> {
    Status(&'a str),
    Change {
        plugin_id: &'a str,
        request_id: &'a str,
        key: &'a str,
        target: Target<'a>,
    },
}

enum Target<'a> {
    Upgrade(&'a str, &'a str),
    Rollback,
    Disable,
}

impl<'a> OperatorCommand<'a> {
    fn parse(args: &[&'a str]) -> CliResult<Self> {
        let (plugin_id, request_id, key, target) = match args {
            ["status", plugin_id] => return Ok(Self::Status(plugin_id)),
            ["upgrade", plugin_id, request_id, key, version, digest] => {
                (plugin_id, request_id, key, Target::Upgrade(version, digest))
            }
            ["rollback", plugin_id, request_id, key] => {
                (plugin_id, request_id, key, Target::Rollback)
            }
            ["disable", plugin_id, request_id, key] => {
                (plugin_id, request_id, key, Target::Disable)
            }
            _ => {
                return Err(
                    "Invalid plugin command. Use --help to list supported commands.".into(),
                );
            }
        };
        Ok(Self::Change {
            plugin_id,
            request_id,
            key,
            target,
        })
    }
}

impl<'a> Target<'a> {
    fn resolve(
        self,
        runtime: &'a PluginRuntime,
    ) -> CliResult<(PluginAction, &'a str, &'a str, &'static str)> {
        let (action, pair, prompt, unavailable) = match self {
            Self::Upgrade(version, digest) => {
                return Ok((PluginAction::Upgrade, version, digest, "升级插件"));
            }
            Self::Rollback => (
                PluginAction::Rollback,
                runtime
                    .previous_version
                    .as_deref()
                    .zip(runtime.previous_package_sha256.as_deref()),
                "回滚插件至",
                "No previous plugin version is available.",
            ),
            Self::Disable => (
                PluginAction::Disable,
                runtime
                    .active_version
                    .as_deref()
                    .zip(runtime.active_package_sha256.as_deref()),
                "停用插件",
                "No active plugin version is available.",
            ),
        };
        let (version, digest) = pair.ok_or(unavailable)?;
        Ok((action, version, digest, prompt))
    }
}

fn retryable(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Timeout | ClientError::Http(_) | ClientError::Body(_)
    ) || matches!(error, ClientError::Api(problem) if problem.retryable)
}
