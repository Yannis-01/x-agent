//! 为审计过期维护任务接入宿主的实例锁和写入闸门。

use super::access::detached_writes::DetachedWrites;
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{fs::File, sync::Arc};
use tokio::{sync::watch, task::JoinHandle};

pub(super) fn spawn(
    store: SqliteStore,
    stop: watch::Receiver<bool>,
    instance_lock: Arc<File>,
    writes: DetachedWrites,
) -> JoinHandle<()> {
    store.spawn_audit_retention(stop, instance_lock, writes)
}
