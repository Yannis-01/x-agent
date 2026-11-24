//! 使用原生启动器凭据或托管应急专用槽，调用独立的紧急撤销接口。

use super::{CliResult, print_json};
use agent_client_sdk::{
    ClientError, PluginEmergencyOperator, PluginEmergencyRevocation,
    PluginEmergencyRevocationProgress,
};
use std::{env, net::SocketAddr};
use zeroize::Zeroizing;

#[cfg(all(test, any(windows, target_os = "linux", target_os = "macos")))]
#[path = "../../../../tests/unit/bin/codeagent_client/plugins/emergency/tests.rs"]
mod tests;

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    run_with_credentials(
        address,
        args,
        || env::var("CODEAGENT_BEARER_TOKEN").map(Zeroizing::new),
        PluginEmergencyOperator::from_system_credentials,
    )
    .await
}

async fn run_with_credentials(
    address: SocketAddr,
    args: &[&str],
    explicit: impl FnOnce() -> Result<Zeroizing<String>, env::VarError>,
    managed: impl FnOnce(SocketAddr) -> Result<PluginEmergencyOperator, ClientError>,
) -> CliResult<()> {
    let [plugin_id, version, digest, "--reason", reason, "--confirm"] = args else {
        return Err("Usage: codeagent-client plugin emergency-revoke <plugin-id> <version> <zip-sha256> --reason <reason> --confirm".into());
    };
    // 只有未配置显式启动器令牌时才读取托管应急槽。
    let operator = match explicit() {
        Ok(token) => PluginEmergencyOperator::from_launcher_token(address, &token)?,
        Err(env::VarError::NotPresent) => managed(address)?,
        Err(env::VarError::NotUnicode(_)) => return Err(ClientError::InvalidToken.into()),
    };
    let receipt = operator
        .revoke(
            plugin_id,
            &PluginEmergencyRevocation {
                version: (*version).into(),
                package_sha256: (*digest).into(),
                reason: (*reason).into(),
            },
        )
        .await
        .map_err(
            |error| match PluginEmergencyRevocationProgress::from_error(&error) {
                Some(PluginEmergencyRevocationProgress::VisibleSyncUnconfirmed) => {
                    "撤销记录已可见，派发已阻断，持久同步尚待确认。请重发原请求复验。"
                }
                Some(PluginEmergencyRevocationProgress::RecordedPendingConfirmation) => {
                    "撤销记录已持久化，运行时收束或主库投影尚待确认。请重发原请求复验。"
                }
                None => "紧急撤销结果未获确认。",
            },
        )?;
    print_json(&receipt)
}
