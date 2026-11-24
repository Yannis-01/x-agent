//! 命令行手动备份确认，令牌保留在当前进程内。

use super::{CliResult, confirmed, print_json};
use agent_client_sdk::{BackupCommand, Client, ClientError};

pub(super) async fn create(client: &Client, command: &BackupCommand) -> CliResult<()> {
    let confirmation = client.prepare_backup(command).await?;
    eprintln!(
        "创建全量备份？请在 {} 秒内输入 yes 确认。",
        confirmation.expires_in_seconds()
    );
    if !confirmed()? {
        return Err("Backup confirmation declined.".into());
    }
    loop {
        match client.confirm_backup(&confirmation).await {
            Ok(report) => return print_json(&report),
            Err(error) if retryable(&error) => {
                // 重试继续使用原令牌，避免请求已完成但回执丢失后再次创建备份。
                eprintln!(
                    "{}。输入 yes 重试原请求。",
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

fn retryable(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Timeout | ClientError::Http(_) | ClientError::Body(_)
    ) || matches!(error, ClientError::Api(problem) if problem.retryable)
}
