//! 凭据注销命令。设备批量撤销必须使用明确传入的可信启动器令牌。

use super::{CliResult, ordinary_client, update};
use core_sdk::Client;
use std::{env, io, net::SocketAddr};
use zeroize::Zeroizing;

pub(super) async fn run(address: SocketAddr, args: &[&str], force_only: bool) -> CliResult<()> {
    let preflight = update::Preflight::Authentication { force_only };
    match args {
        ["logout"] => {
            let client = ordinary_client(address).await?;
            let _ = preflight.permits(&client).await;
            client.logout().await?;
        }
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
            let _ = preflight.permits(&client).await;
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
