//! 本机导出目的地、人工确认和无覆盖发布。

use super::{CliResult, confirmed, export_destination::ExportDestination, print_json};
use agent_client_sdk::{Client, SessionLifecycleCommand};
use agent_contracts::SessionId;
use std::{io, path::Path};

pub(super) async fn save(
    client: &Client,
    session: &SessionId,
    destination: &Path,
) -> CliResult<()> {
    let destination = ExportDestination::new(destination)?;

    let snapshot = client.get_snapshot(session).await?;
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce)
        .map_err(|_| io::Error::other("cannot generate an export request identifier"))?;
    let suffix = format!("{:032x}", u128::from_be_bytes(nonce));
    let command = SessionLifecycleCommand {
        request_id: format!("export-request-{suffix}").into(),
        idempotency_key: format!("export-key-{suffix}").into(),
        state_version: snapshot.state_version,
    };
    let confirmation = client.prepare_session_export(session, &command).await?;
    eprintln!(
        "导出会话 {} 到 {}？输入 yes 确认。",
        session.as_str().escape_debug(),
        destination.path().to_string_lossy().escape_debug()
    );
    if !confirmed()? {
        return Err("Session export confirmation declined.".into());
    }

    // 下载和校验完成后才在用户选定目录写入。并发创建同名文件时保留已有文件。
    let receipt = client.confirm_session_export(&confirmation).await?;
    let bytes = client.download_session_export(session, &receipt).await?;
    destination.publish(&bytes)?;
    print_json(&receipt)
}
