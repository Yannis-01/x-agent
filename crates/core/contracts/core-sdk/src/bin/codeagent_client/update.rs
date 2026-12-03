use super::{CliResult, ordinary_client, print_json};
use core_sdk::{Client, UpdateStream};
use std::{
    env,
    future::Future,
    io::{self, IsTerminal, Write},
    net::SocketAddr,
    time::Duration,
};
use updates_and_operations_contracts::wire::{
    ApplyRequest, DownloadRequest, FEATURE, InstallRequest, InstallResult, UpdateCheck,
    UpdateFrame, UpdateKind, VersionAccess,
};

const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(1);
const ACCESS_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
pub(super) enum Preflight {
    Command { force_only: bool },
    Authentication { force_only: bool },
    Install,
}

impl Preflight {
    pub(super) async fn permits(self, client: &Client) -> bool {
        if !standard_entrypoint()
            || !client
                .capabilities()
                .features
                .iter()
                .any(|name| name == FEATURE)
        {
            return true;
        }
        tokio::time::timeout(PREFLIGHT_TIMEOUT, async {
            if !matches!(self, Self::Authentication { .. })
                && let Ok(Ok(response)) =
                    tokio::time::timeout(ACCESS_TIMEOUT, client.check_version_access()).await
                && let Some(denial) = response.into_denial()
            {
                let _ = write_denial(&denial, &mut io::stderr().lock());
                return false;
            }
            if let Self::Command { force_only } | Self::Authentication { force_only } = self {
                check_and_report(client, force_only).await;
            }
            true
        })
        .await
        .unwrap_or(true)
    }

    pub(super) async fn with_launcher(
        self,
        address: SocketAddr,
        command: impl Future<Output = CliResult<()>>,
    ) -> CliResult<()> {
        // Operator-specific credentials stay within their own command scopes.
        if standard_entrypoint() && env::var_os("CODEAGENT_BEARER_TOKEN").is_some() {
            let permitted = tokio::time::timeout(PREFLIGHT_TIMEOUT, async {
                match ordinary_client(address).await {
                    Ok(client) => self.permits(&client).await,
                    Err(_) => true,
                }
            })
            .await
            .unwrap_or(true);
            if !permitted {
                return Ok(());
            }
        }
        command.await
    }
}

fn standard_entrypoint() -> bool {
    let entrypoint = env::var("CODEAGENT3_ENTRYPOINT").unwrap_or_else(|_| "cli3.x".into());
    matches!(entrypoint.as_str(), "cli3.x" | "sdk-cli" | "mcp")
}

async fn check_and_report(client: &Client, force_only: bool) {
    let checked = if force_only {
        client.check_forced_update().await
    } else {
        client.check_update().await
    };
    if let Ok(check) = checked {
        let _ = write_notices(&check, force_only, &mut io::stderr().lock());
    }
}

fn write_denial(denial: &VersionAccess, output: &mut impl Write) -> io::Result<()> {
    let version = denial
        .current_version
        .as_deref()
        .filter(|version| !version.trim().is_empty())
        .map(|version| format!(" {} ", version.escape_debug()))
        .unwrap_or_default();
    writeln!(
        output,
        "当前版本{version}不在您的灰度授权范围内，请回退到已获授权的版本。"
    )?;
    if let Some(package) = &denial.rollback_package {
        writeln!(
            output,
            "可回退到版本 {}。",
            package.package_version.escape_debug()
        )?;
        writeln!(output, "下载地址 {}", package.download_url.escape_debug())?;
    }
    output.flush()
}

fn write_notices(check: &UpdateCheck, force_only: bool, output: &mut impl Write) -> io::Result<()> {
    if let Some(deadline) = &check.disabled_at {
        writeln!(output, "当前版本将于 {} 停用。", deadline.escape_debug())?;
    }
    if let Some(version) = &check.staged_version {
        writeln!(
            output,
            "版本 {} 已暂存，重启后生效。",
            version.escape_debug()
        )?;
    }
    if !force_only && check.silent_update_failed {
        writeln!(
            output,
            "后台更新已停止重试，请运行 codeagent-client update check。"
        )?;
    }
    let Some(offer) = check.available_update() else {
        return Ok(());
    };
    let version = offer.version.escape_debug();
    let mandatory = offer.force == Some(true)
        || check
            .offer
            .as_ref()
            .is_some_and(|offer| offer.kind == UpdateKind::Forced);
    if mandatory && check.background_preparation && !check.silent_update_failed {
        writeln!(output, "后台正在准备版本 {version}。")
    } else if mandatory || (!force_only && check.silent_update_failed) {
        writeln!(
            output,
            "当前版本需要更新至 {version}。请运行 codeagent-client update。"
        )
    } else if !force_only {
        writeln!(
            output,
            "有新版本 {version} 可用。可运行 codeagent-client update。"
        )
    } else {
        Ok(())
    }
}

pub(super) async fn run(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    let client = ordinary_client(address).await?;
    match args {
        ["check"] => print_json(&client.check_update().await?),
        ["access"] => print_json(&client.check_version_access().await?),
        ["prepare"] => report(client.prepare_update().await?, true)
            .await
            .map(|_| ()),
        [] | ["--force" | "-f"] => {
            let check = client.check_update().await?;
            let Some(offer) = check.available_update() else {
                return print_json(&check);
            };
            if args.is_empty() && !confirm(&offer.version)? {
                return Ok(());
            }
            if client.supports_apply_update() {
                let offer_id = check
                    .offer_id
                    .ok_or("The release service did not identify the offered build")?;
                let (_, receipt) = report(
                    client.apply_update(&ApplyRequest { offer_id }).await?,
                    false,
                )
                .await?;
                let receipt =
                    receipt.ok_or("The release service did not return an update receipt")?;
                if receipt.installed_version != offer.version || !receipt.success {
                    return Err("The update receipt does not match the confirmed version".into());
                }
                return print_json(&receipt);
            }
            let (path, _) = report(
                client
                    .download_update(&DownloadRequest {
                        url: offer.download_url,
                        sha256: offer.sha256,
                        dest_path: None,
                    })
                    .await?,
                true,
            )
            .await?;
            let path = path.ok_or("The release service did not return a download receipt")?;
            install_path(&client, path, Some(&offer.version)).await
        }
        _ => Err("Usage: codeagent-client update [check|access|prepare|-f]".into()),
    }
}

pub(super) async fn install(address: SocketAddr, args: &[&str]) -> CliResult<()> {
    let [path] = args else {
        return Err("Usage: codeagent-client install <download-path>".into());
    };
    let client = ordinary_client(address).await?;
    if !Preflight::Install.permits(&client).await {
        return Ok(());
    }
    install_path(&client, (*path).into(), None).await
}

async fn install_path(
    client: &Client,
    local_path: String,
    expected_version: Option<&str>,
) -> CliResult<()> {
    let receipt = client
        .install_update(&InstallRequest { local_path })
        .await?;
    if !receipt.success {
        return Err(receipt.message.into());
    }
    if expected_version.is_some_and(|expected| receipt.installed_version != expected) {
        return Err("The install receipt does not match the confirmed version".into());
    }
    print_json(&receipt)
}

async fn report(
    mut stream: UpdateStream,
    show_completion: bool,
) -> CliResult<(Option<String>, Option<InstallResult>)> {
    while let Some(frame) = stream.next_frame().await? {
        if show_completion || !matches!(frame, UpdateFrame::Complete { success: true, .. }) {
            print_json(&frame)?;
        }
        if let UpdateFrame::Complete {
            success,
            local_path,
            message,
            receipt,
            ..
        } = frame
        {
            return if success {
                Ok((local_path, receipt))
            } else {
                Err(message.into())
            };
        }
    }
    Err("The update stream ended without a receipt".into())
}

fn confirm(version: &str) -> CliResult<bool> {
    if !io::stdin().is_terminal() {
        return Err(
            "Use --force to confirm a product update without an interactive terminal".into(),
        );
    }
    eprint!("Install CodeAgent {}? [y/N] ", version.escape_debug());
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
