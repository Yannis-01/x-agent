//! 显式状态命令从服务读取已核验的备份和恢复数据。

use crate::{Result, screen::Screen, stream::is_session_recovery_required};
use agent_client_sdk::{BackupRecoveryReadiness, Client, ServiceStatus, SessionBackupStatus};
use std::io::{self, Write};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) async fn show(client: &Client, screen: &mut Screen<impl Write>) -> Result<()> {
    let status = client.service_status().await?;
    let maintenance = status.status == "maintenance";
    screen.line(&format!(
        "服务状态 {}，活动会话 {}。",
        crate::screen::safe_line(&status.status),
        status.active_sessions
    ))?;
    show_service_backup(&status, |line| screen.line(line))?;
    screen.observe_service_status(status)?;
    if maintenance {
        return Ok(());
    }

    screen.status()?;
    match client.session_backup_status(screen.session()).await {
        Ok(backup) => show_session_backup(&backup, |line| screen.line(line))?,
        Err(error) if is_session_recovery_required(&error) => return Err(error.into()),
        // 旧服务可能未提供会话备份查询，保留已成功读取的状态。
        Err(_) => screen.line("会话备份状态暂不可用。")?,
    }
    Ok(())
}

pub(crate) fn show_service_backup(
    status: &ServiceStatus,
    mut line: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(at) = status
        .last_successful_full_backup_unix_seconds
        .and_then(utc_seconds)
    {
        line(&format!("最近已验证全量备份 {at}。"))?;
    }
    if status.status == "ready"
        && let Some(days) = status.backup_retention_days
    {
        line(&format!("自动备份保留 {days} 天。"))?;
    }
    if let Some(recovery) = &status.last_backup_recovery
        && recovery.reached == BackupRecoveryReadiness::ReadOnlyMaintenance
        && let Some(at) = utc_seconds(recovery.completed_at_unix_seconds)
    {
        line(&format!(
            "最近一次恢复到只读维护耗时 {} 毫秒，完成于 {at}。",
            recovery.duration_millis
        ))?;
    }
    Ok(())
}

fn show_session_backup(
    backup: &SessionBackupStatus,
    mut line: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let position = |label, cursor: Option<&agent_contracts::EventCursor>| {
        cursor.map_or_else(
            || format!("{label}未知"),
            |value| format!("{label} {}", value.sequence()),
        )
    };
    let recovered = backup.recoverable_cursor.as_ref();
    let current = backup.current_cursor.as_ref();
    line(&format!(
        "{}，{}。",
        position("可恢复事件序号", recovered),
        position("主库事件序号", current)
    ))?;
    if recovered.is_some() && recovered == current {
        return line("已覆盖当前会话事件。");
    }
    if let Some(window) = backup.possible_event_loss_window
        && let Some(earliest) = utc_millis(window.earliest_unix_millis)
        && let Some(latest) = utc_millis(window.latest_unix_millis)
    {
        line(&format!("可能丢失的事件时间 {earliest} 至 {latest}。"))
    } else {
        line("可能丢失的事件时间未知。")
    }
}

fn utc_seconds(seconds: u64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(i64::try_from(seconds).ok()?)
        .ok()?
        .format(&Rfc3339)
        .ok()
}

fn utc_millis(millis: u64) -> Option<String> {
    // 丢失区间由服务从未覆盖事件核验，按原毫秒精度显示。
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .ok()?
        .format(&Rfc3339)
        .ok()
}
