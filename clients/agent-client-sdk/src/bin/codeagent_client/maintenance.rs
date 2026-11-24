//! 人工维护只接受显式原生启动器令牌，预览成功后再确认。

use super::{CliResult, confirmed, print_json};
use agent_client_sdk::{ClientError, MaintenanceAction, MaintenanceCommand, MaintenanceOperator};
use std::{env, net::SocketAddr};
use zeroize::Zeroizing;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    let operation = match args {
        ["status"] => None,
        ["enter", request_id, key] => Some((MaintenanceAction::Enter, *request_id, *key)),
        ["exit", request_id, key] => Some((MaintenanceAction::Exit, *request_id, *key)),
        _ => {
            return Err(
                "Invalid maintenance command. Use --help to list supported commands.".into(),
            );
        }
    };
    let token = match env::var("CODEAGENT_BEARER_TOKEN") {
        Ok(token) => Zeroizing::new(token),
        Err(env::VarError::NotPresent) => {
            return Err(
                "Manual maintenance requires a trusted launcher CODEAGENT_BEARER_TOKEN.".into(),
            );
        }
        Err(env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidToken.into()),
    };
    let operator = MaintenanceOperator::from_launcher_token(address, &token)?;
    drop(token);
    let status = operator.status().await?;
    let Some((action, request_id, key)) = operation else {
        return print_json(&status);
    };
    let preview = operator
        .prepare(&MaintenanceCommand {
            action,
            request_id: request_id.into(),
            idempotency_key: key.into(),
            expected_revision: status.revision,
        })
        .await?;
    let verb = match action {
        MaintenanceAction::Enter => "进入维护并排空活动 Turn",
        MaintenanceAction::Exit => "检查就绪条件并退出维护",
    };
    eprintln!(
        "当前维护修订 {}。{}？请在 {} 秒内输入 yes 确认。",
        status.revision,
        verb,
        preview.expires_in_seconds()
    );
    if !confirmed()? {
        return Err("Maintenance confirmation declined.".into());
    }
    // 未确认的传输结果只重放原请求及原确认令牌。
    let receipt = match operator.confirm(&preview).await {
        Err(error) if retryable_confirmation(&error) => operator.confirm(&preview).await?,
        result => result?,
    };
    print_json(&receipt)
}

fn retryable_confirmation(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Timeout
            | ClientError::Http(_)
            | ClientError::Body(_)
            | ClientError::Decode(_)
            | ClientError::HttpStatus(502..=504)
    ) || matches!(error, ClientError::Api(problem) if problem.retryable && matches!(problem.status, 429 | 503 | 504))
}
