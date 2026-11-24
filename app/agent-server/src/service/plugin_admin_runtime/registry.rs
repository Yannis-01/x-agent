//! HTTP 管理按插件 ID 选择适配器，生命周期操作仍由各运行环境执行。

use super::{PluginAdminCommand, PluginAdminError, PluginAdminStatus};
use crate::service::{wasi_online::WasiHealthView, worker_health::WorkerHealthView};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

#[async_trait::async_trait]
pub(crate) trait PluginAdminAdapter: Send + Sync {
    fn plugin_id(&self) -> &str;

    async fn admin_status(&self, plugin_id: &str) -> Result<PluginAdminStatus, PluginAdminError>;

    async fn observe_runtime(
        &self,
        plugin_id: &str,
    ) -> Result<(PluginAdminStatus, Option<WorkerHealthView>), PluginAdminError> {
        Ok((self.admin_status(plugin_id).await?, None))
    }

    async fn observe_wasi_runtime(
        &self,
        _plugin_id: &str,
    ) -> Result<Option<(PluginAdminStatus, WasiHealthView)>, PluginAdminError> {
        Ok(None)
    }

    async fn preview_plugin_admin(
        &self,
        command: &PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError>;

    async fn apply_plugin_admin(
        &self,
        command: PluginAdminCommand,
    ) -> Result<PluginAdminStatus, PluginAdminError>;

    async fn prepare_plugin_admin_baseline(
        &self,
        command: &PluginAdminCommand,
        allow_initialize: bool,
    ) -> Result<(), PluginAdminError>;

    async fn acquire_plugin_admin_permit(&self) -> OwnedMutexGuard<()>;

    async fn manual_worker_target(
        &self,
    ) -> Result<Option<crate::service::worker_health::WorkerProbeTarget>, PluginAdminError> {
        Ok(None)
    }

    fn freeze_plugin_admin_automation(&self);

    /// 有状态升级在回执与状态快照同事务落盘后才可接纳新调用。
    async fn settle_plugin_admin(&self, _: &str, _: bool) -> Result<(), PluginAdminError> {
        Ok(())
    }
}

pub(crate) type PluginAdminHandle = Arc<dyn PluginAdminAdapter>;

#[derive(Clone, Default)]
pub(crate) struct PluginAdminRegistry(Arc<BTreeMap<String, PluginAdminHandle>>);

impl PluginAdminRegistry {
    /// 注册由可信启动器选定的唯一管理对象。重复身份应暴露为装配错误。
    pub(crate) fn register(
        &mut self,
        adapter: impl PluginAdminAdapter + 'static,
    ) -> io::Result<()> {
        let plugin_id = adapter.plugin_id().to_owned();
        match Arc::make_mut(&mut self.0).entry(plugin_id) {
            Entry::Vacant(entry) => {
                entry.insert(Arc::new(adapter));
                Ok(())
            }
            Entry::Occupied(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "duplicate plugin administration identity",
            )),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn get(&self, plugin_id: &str) -> Option<PluginAdminHandle> {
        self.0.get(plugin_id).cloned()
    }

    pub(crate) fn health_targets(&self, limit: usize) -> (Vec<PluginAdminHandle>, bool) {
        (
            self.0.values().take(limit).cloned().collect(),
            self.0.len() > limit,
        )
    }
}

/// 人工确认和自动管理共享写许可。未终结回执时，冻结自动发布以保护恢复证据。
#[derive(Clone, Default)]
pub(crate) struct PluginAdminMutation {
    permit: Arc<Mutex<()>>,
    frozen: Arc<AtomicBool>,
}

impl PluginAdminMutation {
    pub(crate) async fn acquire(&self) -> OwnedMutexGuard<()> {
        self.permit.clone().lock_owned().await
    }

    pub(super) fn try_acquire(&self) -> Option<MutexGuard<'_, ()>> {
        self.permit.try_lock().ok()
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::Acquire)
    }

    pub(crate) fn freeze(&self) {
        self.frozen.store(true, Ordering::Release);
    }
}
