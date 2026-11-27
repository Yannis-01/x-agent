//! 维护告警和确认审计使用独立文件，不打开主库、WAL 或恢复镜像的写连接。

use super::{
    backup_catalog::{plain_directory, require_regular},
    status_file::{sync_private_file_parent, write_private_file},
};
use codeagent_plugin_session_management::storage::{InboxNotification, NotificationAckReceipt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::watch;

const NAME: &str = "maintenance-notices.json";
const MAX_BYTES: usize = 1024 * 1024;
const RETENTION_SECONDS: i64 = 90 * 24 * 3600;
const SUBJECT: &str = "local-user";

#[cfg(test)]
#[path = "../../tests/unit/service/maintenance_notice/tests.rs"]
mod tests;

#[derive(Clone)]
pub(crate) struct MaintenanceNotice(Arc<OpenNotice>);

/// HTTP、凭据鉴权和桌面投递读取同一个已持久发布的维护代次。
#[derive(Clone)]
pub(crate) struct MaintenanceNotices(watch::Receiver<Option<MaintenanceNotice>>);

impl MaintenanceNotices {
    pub(super) fn channel(
        initial: Option<MaintenanceNotice>,
    ) -> (watch::Sender<Option<MaintenanceNotice>>, Self) {
        let (publish, read) = watch::channel(initial);
        (publish, Self(read))
    }

    pub(crate) fn current(&self) -> Option<MaintenanceNotice> {
        self.0.borrow().clone()
    }
}

struct OpenNotice {
    path: PathBuf,
    generation: String,
    guard: Mutex<()>,
    _instance_lock: Arc<File>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    version: u32,
    active: Option<Incident>,
    history: Vec<Incident>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Incident {
    generation: String,
    entered_at: i64,
    #[serde(default, skip_serializing_if = "IncidentKind::is_startup")]
    kind: IncidentKind,
    confirmation: Option<Confirmation>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum IncidentKind {
    #[default]
    Startup,
    PrimaryStorage,
}

impl IncidentKind {
    fn is_startup(&self) -> bool {
        matches!(self, Self::Startup)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    subject_id: String,
    request_digest: String,
    key_digest: String,
    at: i64,
}

#[derive(Debug)]
pub(crate) enum AcknowledgeError {
    Storage(io::Error),
    Conflict,
    NotFound,
}

impl From<io::Error> for AcknowledgeError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

impl MaintenanceNotice {
    pub(super) fn acknowledgement_path(&self) -> String {
        format!(
            "{}/notice-maintenance-{}/acknowledge",
            crate::notifications::LIST_PATH,
            self.0.generation
        )
    }

    /// 只在持有实例锁时切换告警代次，未解决的维护告警跨重启复用原代次。
    pub(crate) fn open(
        data_dir: &Path,
        maintenance: bool,
        instance_lock: Arc<File>,
    ) -> io::Result<Option<Self>> {
        Self::open_with(data_dir, maintenance, instance_lock, None)
    }

    pub(super) fn open_primary_fault(
        data_dir: &Path,
        instance_lock: Arc<File>,
        generation: &str,
    ) -> io::Result<Self> {
        Self::open_with(data_dir, true, instance_lock, Some(generation))?.ok_or_else(invalid_data)
    }

    pub(super) fn allocate_generation() -> io::Result<String> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(io::Error::other)?;
        Ok(hex::encode(nonce))
    }

    fn open_with(
        data_dir: &Path,
        maintenance: bool,
        instance_lock: Arc<File>,
        primary_fault: Option<&str>,
    ) -> io::Result<Option<Self>> {
        if !plain_directory(data_dir)? {
            return Err(invalid_data());
        }
        let path = data_dir.join(NAME);
        let mut ledger = match read(&path)? {
            Some(ledger) => ledger,
            None if !maintenance => return Ok(None),
            None => Ledger {
                version: 1,
                active: None,
                history: Vec::new(),
            },
        };
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let old_history_len = ledger.history.len();
        ledger.history.retain(|item| {
            item.confirmation
                .as_ref()
                .is_some_and(|ack| ack.at.saturating_add(RETENTION_SECONDS) > now)
        });
        let mut changed = ledger.history.len() != old_history_len;
        // 每次运行故障建立新代次，即使健康启动未能归档上一事故。只有同一次发布重试复用代次。
        let replace_stale = primary_fault.is_some_and(|epoch| {
            ledger
                .active
                .as_ref()
                .is_some_and(|active| active.generation != epoch || active.kind.is_startup())
        });
        if (!maintenance || replace_stale)
            && let Some(last) = ledger.active.take()
        {
            if last
                .confirmation
                .as_ref()
                .is_some_and(|ack| ack.at.saturating_add(RETENTION_SECONDS) > now)
            {
                ledger.history.push(last);
            }
            changed = true;
        }
        if maintenance && ledger.active.is_none() {
            let (generation, kind) = match primary_fault {
                Some(epoch) => (epoch.to_owned(), IncidentKind::PrimaryStorage),
                None => (Self::allocate_generation()?, IncidentKind::Startup),
            };
            ledger.active = Some(Incident {
                generation,
                entered_at: now,
                kind,
                confirmation: None,
            });
            changed = true;
        }
        if changed {
            save(&path, &ledger)?;
        } else if ledger.active.is_some() {
            // 上次替换若在目录同步时失败，重试必须重新确认持久性。
            sync_private_file_parent(&path)?;
        }
        Ok(ledger.active.map(|active| {
            Self(Arc::new(OpenNotice {
                path,
                generation: active.generation,
                guard: Mutex::new(()),
                _instance_lock: instance_lock,
            }))
        }))
    }

    pub(crate) fn pending(&self) -> io::Result<Option<InboxNotification>> {
        let _guard = self.0.guard.lock().map_err(|_| invalid_data())?;
        let ledger = self.read_current()?;
        let incident = ledger.active.as_ref().ok_or_else(invalid_data)?;
        if incident.confirmation.is_some() {
            return Ok(None);
        }
        let (severity, title, suggested_action) = match incident.kind {
            IncidentKind::Startup => (
                "warning",
                "服务进入只读维护状态",
                "查看恢复报告并处理存储异常",
            ),
            IncidentKind::PrimaryStorage => (
                "p1",
                "主存储异常，服务进入只读维护",
                "检查本机存储和备份，再重启服务进入恢复流程",
            ),
        };
        Ok(Some(InboxNotification {
            notification_id: incident.notification_id(),
            event_id: incident.event_id(),
            session_id: None,
            turn_id: None,
            category: "maintenance".into(),
            state: "pending".into(),
            occurred_at: timestamp(incident.entered_at)?,
            resource_version: 0,
            severity,
            title,
            suggested_action,
        }))
    }

    pub(crate) fn acknowledge(
        &self,
        notification_id: &str,
        event_id: &str,
        resource_version: i64,
        request_id: &str,
        idempotency_key: &str,
    ) -> Result<NotificationAckReceipt, AcknowledgeError> {
        let _guard = self.0.guard.lock().map_err(|_| invalid_data())?;
        let mut ledger = self.read_current()?;
        let incident = ledger.active.as_mut().ok_or_else(invalid_data)?;
        if incident.notification_id() != notification_id {
            return Err(AcknowledgeError::NotFound);
        }
        if incident.event_id() != event_id || resource_version != 0 {
            return Err(AcknowledgeError::Conflict);
        }
        let key = digest(idempotency_key);
        if ledger.history.iter().any(|past| {
            past.confirmation
                .as_ref()
                .is_some_and(|ack| ack.key_digest == key)
        }) {
            return Err(AcknowledgeError::Conflict);
        }
        let receipt = |at| -> io::Result<NotificationAckReceipt> {
            Ok(NotificationAckReceipt {
                notification_id: notification_id.to_owned(),
                event_id: event_id.to_owned(),
                state: "acknowledged",
                resource_version,
                acknowledged_at: timestamp(at)?,
            })
        };
        if let Some(ack) = &incident.confirmation {
            // 原子替换后父目录同步失败时，精确重试也会再次完成同步再返回回执。
            sync_private_file_parent(&self.0.path)?;
            return receipt(ack.at).map_err(Into::into);
        }
        let now = OffsetDateTime::now_utc()
            .unix_timestamp()
            .max(incident.entered_at);
        incident.confirmation = Some(Confirmation {
            subject_id: SUBJECT.to_owned(),
            request_digest: digest(request_id),
            key_digest: key,
            at: now,
        });
        // 告警状态和审计回执原子发布。确认入口不能变更维护状态或恢复选择。
        save(&self.0.path, &ledger)?;
        receipt(now).map_err(Into::into)
    }

    fn read_current(&self) -> io::Result<Ledger> {
        let ledger = read(&self.0.path)?.ok_or_else(invalid_data)?;
        if !ledger
            .active
            .as_ref()
            .is_some_and(|item| item.generation == self.0.generation)
        {
            return Err(invalid_data());
        }
        Ok(ledger)
    }
}

impl Incident {
    fn notification_id(&self) -> String {
        format!("notice-maintenance-{}", self.generation)
    }

    fn event_id(&self) -> String {
        format!("maintenance-{}", self.generation)
    }

    fn valid(&self) -> bool {
        valid_hex(&self.generation, 32)
            && timestamp(self.entered_at).is_ok()
            && self.confirmation.as_ref().is_none_or(|ack| {
                ack.subject_id == SUBJECT
                    && ack.at >= self.entered_at
                    && timestamp(ack.at).is_ok()
                    && valid_hex(&ack.request_digest, 64)
                    && valid_hex(&ack.key_digest, 64)
            })
    }
}

fn valid_hex(input: &str, len: usize) -> bool {
    input.len() == len
        && input
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn timestamp(epoch: i64) -> io::Result<String> {
    OffsetDateTime::from_unix_timestamp(epoch)
        .map_err(io::Error::other)?
        .format(&Rfc3339)
        .map_err(io::Error::other)
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn read(path: &Path) -> io::Result<Option<Ledger>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    require_regular(&metadata).map_err(|_| invalid_data())?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    require_regular(&metadata).map_err(|_| invalid_data())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid_data());
        }
    }
    let mut bytes = Vec::new();
    file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(invalid_data());
    }
    let ledger: Ledger = serde_json::from_slice(&bytes).map_err(|_| invalid_data())?;
    if ledger.version != 1
        || !ledger.active.as_ref().is_none_or(Incident::valid)
        || !ledger
            .history
            .iter()
            .all(|item| item.confirmation.is_some() && item.valid())
    {
        return Err(invalid_data());
    }
    Ok(Some(ledger))
}

fn save(path: &Path, ledger: &Ledger) -> io::Result<()> {
    let bytes = serde_json::to_vec(ledger)?;
    if bytes.len() >= MAX_BYTES {
        return Err(invalid_data());
    }
    write_private_file(path, ".maintenance-notices-", &bytes)
}

fn invalid_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid maintenance notification ledger",
    )
}
