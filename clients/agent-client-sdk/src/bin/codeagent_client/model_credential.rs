//! 密钥只从管道读取。用户从独立终端确认已通过健康检查的轮换。

use super::{CliResult, print_json};
use agent_client_sdk::{ClientError, ModelCredentialCommand, ProfileOperator};
use agent_local_credentials::MAX_MODEL_CREDENTIAL_BYTES;
use std::{
    env,
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read},
    net::SocketAddr,
};
use zeroize::Zeroizing;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    let action = match args {
        ["status"] => None,
        ["rotate", request_id, key, "--stdin"] => Some((*request_id, *key)),
        _ => return Err("Invalid model-credential command. Use --help for usage.".into()),
    };
    let operator = match env::var("CODEAGENT_BEARER_TOKEN") {
        Ok(token) => ProfileOperator::from_token(address, &Zeroizing::new(token))?,
        Err(env::VarError::NotPresent) => ProfileOperator::from_system_credentials(address)?,
        Err(env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidToken.into()),
    };
    let status = operator.model_credential_status().await?;
    let Some((request_id, key)) = action else {
        return print_json(&status);
    };
    let confirmation = {
        let credential = read_credential()?;
        operator
            .prepare_model_credential(
                &ModelCredentialCommand {
                    request_id: request_id.into(),
                    idempotency_key: key.into(),
                    expected_version: status.active_version,
                },
                std::str::from_utf8(&credential)
                    .map_err(|_| "Invalid model credential encoding.")?,
            )
            .await?
    };
    eprintln!("候选密钥已通过健康检查。请在终端输入 yes 确认轮换。确认有效期为 60 秒。");
    if !confirmed_from_terminal()? {
        return Err("Model credential rotation declined.".into());
    }
    let receipt = match operator.confirm_model_credential(&confirmation).await {
        Err(
            ClientError::Timeout
            | ClientError::Http(_)
            | ClientError::Body(_)
            | ClientError::HttpStatus(503),
        ) => {
            // 超时时保留原确认绑定，重试只可能取得原回执或提交同一请求。
            operator.confirm_model_credential(&confirmation).await?
        }
        result => result?,
    };
    print_json(&receipt)
}

fn read_credential() -> CliResult<Zeroizing<Vec<u8>>> {
    let input = io::stdin();
    if input.is_terminal() {
        return Err(
            "Pipe the credential to standard input without entering it in the terminal.".into(),
        );
    }
    read_bytes(input.lock())
}

fn read_bytes(input: impl Read) -> CliResult<Zeroizing<Vec<u8>>> {
    let mut value = Zeroizing::new(Vec::new());
    input
        .take((MAX_MODEL_CREDENTIAL_BYTES + 3) as u64)
        .read_to_end(&mut value)?;
    let trimmed = value.strip_suffix(b"\n").unwrap_or(&value);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    let length = trimmed.len();
    if !(1..=MAX_MODEL_CREDENTIAL_BYTES).contains(&length)
        || !trimmed.iter().all(u8::is_ascii_graphic)
    {
        return Err("Invalid model credential supplied on standard input.".into());
    }
    value.truncate(length);
    Ok(value)
}

fn confirmed_from_terminal() -> io::Result<bool> {
    #[cfg(windows)]
    let console = "CONIN$";
    #[cfg(not(windows))]
    let console = "/dev/tty";
    let mut answer = String::new();
    BufReader::new(File::open(console)?)
        .take(16)
        .read_line(&mut answer)?;
    Ok(answer.trim() == "yes")
}

#[cfg(test)]
#[path = "../../../tests/unit/bin/codeagent_client/model_credential/tests.rs"]
mod tests;
