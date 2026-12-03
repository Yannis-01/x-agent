//! 系统通知只投影当前本机用户的待确认事实。提交到桌面不触发任何业务动作。

use codeagent_plugin_session_management::storage::SqliteStore;
use sdk_integration_contracts::{InboxNotification, NotificationInbox};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

mod journal;
mod platform;
#[cfg(test)]
use journal::JOURNAL_FILE;
use journal::{Journal, MAX_EVENTS};

const POLL_INTERVAL: Duration = Duration::from_secs(10);
const PAGE_SIZE: u32 = 100;
const MAX_PAGES: usize = 4;
const RETENTION_SECONDS: u64 = 90 * 24 * 60 * 60;

pub type MaintenanceSource = Arc<dyn Fn() -> io::Result<Option<InboxNotification>> + Send + Sync>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopDeliveryState {
    Submitting,
    Interrupted,
    Submitted,
    Unavailable,
    Failed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopDeliveryStatus {
    pub state: DesktopDeliveryState,
    pub occurred_at: u64,
}

pub fn read_status(data_dir: &Path) -> io::Result<Option<DesktopDeliveryStatus>> {
    Ok(Journal::open(data_dir)?.entries.last)
}

/// 托管启动器持有实例锁时运行一次，正常及维护服务共用同一投递记录。
pub async fn run(
    data_dir: PathBuf,
    store: Option<SqliteStore>,
    maintenance: Option<MaintenanceSource>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    run_with_inbox(
        data_dir,
        store.map(|store| Arc::new(store) as Arc<dyn NotificationInbox>),
        maintenance,
        shutdown,
    )
    .await
}

pub(crate) async fn run_with_inbox(
    data_dir: PathBuf,
    store: Option<Arc<dyn NotificationInbox>>,
    maintenance: Option<MaintenanceSource>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    run_with_delivery(
        data_dir,
        store,
        maintenance,
        shutdown,
        || tokio::time::sleep(POLL_INTERVAL),
        platform::deliver,
    )
    .await
}

async fn run_with_delivery<Wait: Future<Output = ()>>(
    data_dir: PathBuf,
    store: Option<Arc<dyn NotificationInbox>>,
    maintenance: Option<MaintenanceSource>,
    mut shutdown: watch::Receiver<bool>,
    next_poll: impl Fn() -> Wait,
    deliver: impl Fn(DesktopNotice, &watch::Receiver<bool>) -> io::Result<()> + Send + Sync + 'static,
) -> io::Result<()> {
    let deliver = Arc::new(deliver);
    let mut dispatcher: Option<Dispatcher> = None;
    let mut source_unavailable = false;
    let mut journal_unavailable = false;
    while !stopping(&shutdown) {
        let data_dir = data_dir.clone();
        let store = store.clone();
        let source = maintenance.clone();
        let stop = shutdown.clone();
        let deliver = Arc::clone(&deliver);
        let result = tokio::task::spawn_blocking(move || {
            let mut dispatch = match dispatcher {
                Some(dispatch) => dispatch,
                None => Dispatcher::open(&data_dir)?,
            };
            let blocked = if stopping(&stop) {
                false
            } else {
                dispatch.poll(store.as_deref(), source.as_ref(), |notice| {
                    deliver(notice, &stop)
                })?
            };
            Ok::<_, io::Error>((dispatch, blocked))
        })
        .await
        .map_err(io::Error::other)?;
        match result {
            Ok((next, blocked)) => {
                dispatcher = Some(next);
                if journal_unavailable {
                    tracing::info!(target: "codeagent_observability", "desktop_notification_journal_recovered");
                    journal_unavailable = false;
                }
                if blocked && !source_unavailable {
                    tracing::warn!(target: "codeagent_observability", "desktop_notification_source_unavailable");
                } else if !blocked && source_unavailable && !stopping(&shutdown) {
                    tracing::info!(target: "codeagent_observability", "desktop_notification_source_recovered");
                }
                source_unavailable = blocked;
            }
            Err(error) => {
                // 原子替换可能已成功。下轮只以磁盘账本为准，避免重复提交。
                dispatcher = None;
                if !journal_unavailable {
                    tracing::warn!(target: "codeagent_observability", kind = ?error.kind(), "desktop_notification_journal_unavailable");
                    journal_unavailable = true;
                }
            }
        }
        tokio::select! {
            () = next_poll() => {}
            _ = shutdown.wait_for(|stop| *stop) => return Ok(()),
        }
    }
    Ok(())
}

fn stopping(shutdown: &watch::Receiver<bool>) -> bool {
    *shutdown.borrow() || shutdown.has_changed().is_err()
}

struct Dispatcher {
    journal: Journal,
    after: Option<String>,
}

impl Dispatcher {
    fn open(data_dir: &Path) -> io::Result<Self> {
        let mut journal = Journal::open(data_dir)?;
        if let Some(last) = &mut journal.entries.last
            && last.state == DesktopDeliveryState::Submitting
        {
            last.state = DesktopDeliveryState::Interrupted;
            journal.persist()?;
        }
        Ok(Self {
            journal,
            after: None,
        })
    }

    fn poll(
        &mut self,
        store: Option<&dyn NotificationInbox>,
        source: Option<&MaintenanceSource>,
        mut deliver: impl FnMut(DesktopNotice) -> io::Result<()>,
    ) -> io::Result<bool> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let (maintenance, source_unavailable) = match source.map(|read| read()) {
            Some(Ok(entry)) => (entry, false),
            Some(Err(_)) => (None, true),
            None => (None, false),
        };
        if let Some(entry) = maintenance
            && self.try_deliver(&entry, now, &mut deliver)?
        {
            return Ok(source_unavailable);
        }
        let Some(store) = store else {
            return Ok(source_unavailable);
        };
        if store.check_health().is_err() {
            // 维护期间只查询独立告警。主库中的旧通知不进入投递。
            self.after = None;
            return Ok(source_unavailable);
        }
        for _ in 0..MAX_PAGES {
            let Ok(rows) = store.list("local-user", self.after.as_deref(), PAGE_SIZE) else {
                // 读取失败没有记录投递意图。下轮从同一个收件箱首页重新读取。
                self.after = None;
                return Ok(true);
            };
            let end = rows.len() < PAGE_SIZE as usize;
            for row in rows {
                if store.check_health().is_err() {
                    self.after = None;
                    return Ok(source_unavailable);
                }
                let delivered = self.try_deliver(&row, now, &mut deliver)?;
                self.after = Some(row.notification_id);
                if delivered {
                    return Ok(source_unavailable);
                }
            }
            if end {
                self.after = None;
                break;
            }
        }
        Ok(source_unavailable)
    }

    fn try_deliver(
        &mut self,
        entry: &InboxNotification,
        now: u64,
        deliver: impl FnOnce(DesktopNotice) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some(notice) = DesktopNotice::from_entry(entry) else {
            return Ok(false);
        };
        let key = hex::encode(Sha256::digest(entry.event_id.as_bytes()));
        let entries = &mut self.journal.entries;
        if entries
            .seen
            .get(&key)
            .is_some_and(|at| now.saturating_sub(*at) < RETENTION_SECONDS)
        {
            return Ok(false);
        }
        entries
            .seen
            .retain(|_, at| now.saturating_sub(*at) < RETENTION_SECONDS);
        if entries.seen.len() == MAX_EVENTS {
            return Err(io::Error::other(
                "desktop notification delivery journal is full",
            ));
        }
        let previous = entries.last.replace(DesktopDeliveryStatus {
            state: DesktopDeliveryState::Submitting,
            occurred_at: now,
        });
        entries.seen.insert(key.clone(), now);
        if let Err(error) = self.journal.persist() {
            self.journal.entries.seen.remove(&key);
            self.journal.entries.last = previous;
            return Err(error);
        }
        // 精确一次无法跨进程保证。已登记的事件不重弹，状态面板继续显示待确认事实。
        let state = match deliver(notice) {
            Ok(()) => DesktopDeliveryState::Submitted,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                DesktopDeliveryState::Interrupted
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotConnected
                        | io::ErrorKind::Unsupported
                ) =>
            {
                DesktopDeliveryState::Unavailable
            }
            Err(_) => DesktopDeliveryState::Failed,
        };
        self.journal.entries.last = Some(DesktopDeliveryStatus {
            state,
            occurred_at: now,
        });
        self.journal.persist()?;
        Ok(true)
    }
}

#[derive(Clone, Copy)]
enum DesktopNotice {
    Approval,
    TurnFailure,
    PluginFailure,
    BackupFailure,
    Security,
    EmergencyPluginRevocation,
    Maintenance,
    PrimaryStorageIncident,
}

impl DesktopNotice {
    fn from_entry(entry: &InboxNotification) -> Option<Self> {
        if entry.state != "pending"
            || entry.event_id.trim().is_empty()
            || entry.event_id.len() > 512
        {
            return None;
        }
        match entry.category.as_str() {
            "approval" => Some(Self::Approval),
            "turn_failure" => Some(Self::TurnFailure),
            "plugin_failure" => Some(Self::PluginFailure),
            "backup_failure" => Some(Self::BackupFailure),
            "security" if entry.severity == "p0" => Some(Self::EmergencyPluginRevocation),
            "security" => Some(Self::Security),
            "maintenance" if entry.severity == "p1" => Some(Self::PrimaryStorageIncident),
            "maintenance" => Some(Self::Maintenance),
            _ => None,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Approval => "CodeAgent 操作等待审批",
            Self::TurnFailure => "CodeAgent 会话任务失败或待核对",
            Self::PluginFailure => "CodeAgent 插件操作失败",
            Self::BackupFailure => "CodeAgent 本机备份失败",
            Self::Security => "CodeAgent 安全提醒",
            Self::EmergencyPluginRevocation => "CodeAgent P0 插件紧急撤销",
            Self::Maintenance => "CodeAgent 服务维护",
            Self::PrimaryStorageIncident => "CodeAgent P1 主存储异常",
        }
    }

    fn body(self) -> &'static str {
        match self {
            Self::Approval => "在 CodeAgent 状态面板打开会话，核对审批内容后再决定。",
            Self::TurnFailure => "在 CodeAgent 状态面板查看任务状态和建议操作。",
            Self::PluginFailure => "在 CodeAgent 状态面板查看插件状态。",
            Self::BackupFailure => "在 CodeAgent 状态面板查看备份状态。",
            Self::Security => "在 CodeAgent 状态面板查看安全事件和建议操作。",
            Self::EmergencyPluginRevocation => {
                "受影响签名版本已停止接纳调用。请检查插件状态和未确认的调用结果。"
            }
            Self::Maintenance => "在 CodeAgent 状态面板查看维护状态和建议操作。",
            Self::PrimaryStorageIncident => {
                "服务已进入只读维护。检查本机存储和备份，再重启服务进入恢复流程。"
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/desktop_notifications/tests.rs"]
mod tests;
