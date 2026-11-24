//! 凭据注销命令。设备批量撤销必须使用明确传入的可信启动器令牌。

use super::{CliResult, ordinary_client};
use agent_client_sdk::Client;
use std::{env, io, net::SocketAddr};
use zeroize::Zeroizing;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    match args {
        ["logout"] => ordinary_client(address).await?.logout().await?,
        ["revoke-device", device_id, "--confirm"] => {
            let token = env::var("CODEAGENT_BEARER_TOKEN")
                .map(Zeroizing::new)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "trusted launcher token required",
                    )
                })?;
            let client = Client::connect(address, Some(&token)).await?;
            drop(token);
            client.revoke_device(device_id).await?;
        }
        _ => {
            return Err(
                "expected credential logout or credential revoke-device <device-id> --confirm"
                    .into(),
            );
        }
    }
    Ok(())
}
