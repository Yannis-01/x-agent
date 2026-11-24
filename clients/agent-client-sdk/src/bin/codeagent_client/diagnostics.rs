//! 脱敏诊断包的用户确认、幂等重试和本机保存。

use super::{CliResult, confirmed, export_destination::ExportDestination, print_json};
use agent_client_sdk::{Client, ClientError, DiagnosticsExportCommand};
use std::{io, path::Path};

pub(super) async fn save(client: &Client, selected: &Path) -> CliResult<()> {
    let destination = ExportDestination::new(selected)?;
    let mut random = [0; 16];
    getrandom::fill(&mut random)
        .map_err(|_| io::Error::other("cannot generate diagnostics export request identifier"))?;
    let nonce = format!("{:032x}", u128::from_be_bytes(random));
    let command = DiagnosticsExportCommand {
        request_id: format!("diagnostics-request-{nonce}").into(),
        idempotency_key: format!("diagnostics-key-{nonce}").into(),
    };
    let confirmation = client.prepare_diagnostics_export(&command).await?;
    eprintln!(
        "生成脱敏诊断包并保存到 {}？输入 yes 确认。",
        destination.path().to_string_lossy().escape_debug()
    );
    if !confirmed()? {
        return Err("Diagnostics export confirmation declined.".into());
    }
    // 传输结果不确定时只重放原对象，保持用户确认和已提交审计的幂等绑定。
    let receipt = match client.confirm_diagnostics_export(&confirmation).await {
        Err(error) if retryable(&error) => client.confirm_diagnostics_export(&confirmation).await?,
        result => result?,
    };
    let archive = match client.download_diagnostics_export(&receipt).await {
        Err(error) if retryable(&error) => client.download_diagnostics_export(&receipt).await?,
        result => result?,
    };
    destination.publish(&archive)?;
    print_json(&receipt)
}

fn retryable(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Timeout | ClientError::Http(_) | ClientError::Body(_)
    ) || matches!(error, ClientError::Api(problem) if problem.retryable && matches!(problem.status, 429 | 503 | 504))
}
