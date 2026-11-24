//! 显式签发状态面板连接码，启动器令牌不随结果输出。

use super::{CliResult, print_json};
use agent_client_sdk::{BrowserBootstrap, ClientError};
use serde_json::json;
use std::{env, net::SocketAddr};
use zeroize::Zeroizing;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    if args != ["code"] {
        return Err("Invalid browser command. Use --help to list supported commands.".into());
    }
    let issuer = match env::var("CODEAGENT_BEARER_TOKEN") {
        Ok(token) => {
            let token = Zeroizing::new(token);
            BrowserBootstrap::from_token(address, &token)?
        }
        Err(env::VarError::NotPresent) => BrowserBootstrap::from_system_credentials(address)?,
        Err(env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidToken.into()),
    };
    let code = issuer.issue().await?;
    print_json(&json!({
        "origin": code.origin, "device_id": code.device_id,
        "nonce": code.expose_nonce(), "expires_at": code.expires_at,
    }))
}
