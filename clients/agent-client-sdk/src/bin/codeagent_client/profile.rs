//! 从用户指定的本地文件读取 YAML，预览仅显示字段名。

use super::{CliResult, confirmed, print_json};
use agent_client_sdk::{ClientError, ProfileChange, ProfileCommand, ProfileOperator};
use std::{env, fs::File, io::Read, net::SocketAddr};
use zeroize::Zeroizing;

const MAX_YAML: u64 = 64 * 1024;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    let action = match args {
        ["status"] => None,
        ["update", yaml, request, key] => {
            Some((ProfileChange::Update(read_yaml(yaml)?), *request, *key))
        }
        ["rollback", request, key] => Some((ProfileChange::Rollback, *request, *key)),
        _ => return Err("Invalid profile command. Use --help to list supported commands.".into()),
    };
    let operator = match env::var("CODEAGENT_BEARER_TOKEN") {
        Ok(token) => ProfileOperator::from_token(address, &Zeroizing::new(token))?,
        Err(env::VarError::NotPresent) => ProfileOperator::from_system_credentials(address)?,
        Err(env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidToken.into()),
    };
    let status = operator.status().await?;
    let Some((change, request, key)) = action else {
        return print_json(&status);
    };
    let preview = operator
        .prepare(&ProfileCommand {
            expected_revision: status.revision,
            request_id: request.into(),
            idempotency_key: key.into(),
            change,
        })
        .await?;
    eprintln!(
        "当前修订 {}。将修改 {}。请在 {} 秒内输入 yes 确认。",
        status.revision,
        preview.fields().join("、"),
        preview.expires_in_seconds()
    );
    if !confirmed()? {
        return Err("Profile confirmation declined.".into());
    }
    loop {
        match operator.confirm(&preview).await {
            Ok(receipt) => return print_json(&receipt),
            Err(error) if retryable(&error) => {
                // 原变更可能已经提交。保留原确认令牌和幂等键读取回执。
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

fn read_yaml(path: &str) -> CliResult<String> {
    let file = File::open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.len() > MAX_YAML {
        return Err("Expected a regular YAML file no larger than 64 KiB.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_YAML + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_YAML {
        return Err("Expected a YAML file no larger than 64 KiB.".into());
    }
    Ok(String::from_utf8(bytes)?)
}

fn retryable(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Timeout | ClientError::Http(_) | ClientError::Body(_)
    ) || matches!(error, ClientError::Api(problem) if problem.retryable)
}
