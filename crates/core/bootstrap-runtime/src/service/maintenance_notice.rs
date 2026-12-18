//! 维护告警和确认审计使用独立文件，不打开主库、WAL 或恢复镜像的写连接。

use super::{
    backup_catalog::{plain_directory, require_regular},
    status_file::{sync_private_file_parent, write_private_file},
};
use codeagent_plugin_session_management::storage::{InboxNotification, NotificationAckReceipt};
pub(crate) use codeagent_plugin_updates_and_operations::maintenance_notice::AcknowledgeError;
use codeagent_plugin_updates_and_operations::maintenance_notice::{
    self as notice, Ledger, MAX_BYTES,
};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use time::OffsetDateTime;
use tokio::sync::watch;

const NAME: &str = "maintenance-notices.json";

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
        notice::allocate_generation()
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
            None => Ledger::empty(),
        };
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let changed =
            ledger.reconcile(maintenance, primary_fault, now, Self::allocate_generation)?;
        if changed {
            save(&path, &ledger)?;
        } else if ledger.active_generation().is_some() {
            // 上次替换若在目录同步时失败，重试必须重新确认持久性。
            sync_private_file_parent(&path)?;
        }
        Ok(ledger.active_generation().map(|generation| {
            Self(Arc::new(OpenNotice {
                path,
                generation: generation.to_owned(),
                guard: Mutex::new(()),
                _instance_lock: instance_lock,
            }))
        }))
    }

    pub(crate) fn pending(&self) -> io::Result<Option<InboxNotification>> {
        let _guard = self.0.guard.lock().map_err(|_| invalid_data())?;
        let ledger = self.read_current()?;
        ledger.pending(&self.0.generation)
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
        let acknowledgement = ledger.acknowledge(
            &self.0.generation,
            notification_id,
            event_id,
            resource_version,
            request_id,
            idempotency_key,
        )?;
        if acknowledgement.changed {
            save(&self.0.path, &ledger)?;
        } else {
            sync_private_file_parent(&self.0.path)?;
        }
        Ok(acknowledgement.receipt)
    }

    fn read_current(&self) -> io::Result<Ledger> {
        let ledger = read(&self.0.path)?.ok_or_else(invalid_data)?;
        if ledger.active_generation() != Some(self.0.generation.as_str()) {
            return Err(invalid_data());
        }
        Ok(ledger)
    }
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
    Ledger::parse(&bytes).map(Some)
}

fn save(path: &Path, ledger: &Ledger) -> io::Result<()> {
    let bytes = ledger.to_vec()?;
    write_private_file(path, ".maintenance-notices-", &bytes)
}

fn invalid_data() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid maintenance notification ledger",
    )
}
