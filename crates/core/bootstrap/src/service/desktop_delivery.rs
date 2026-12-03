//! 桌面通知轮询由发布它的代次管理，系统投递和日志仍使用原适配器。

use crate::desktop_notifications::{MaintenanceSource, run_with_inbox};
pub(super) use background_jobs_contracts::services::{Completion, DesktopDeliveryService};
pub(super) use codeagent_plugin_background_jobs::background::DesktopDeliveryPlugin;
use sdk_integration_contracts::NotificationInbox;

use std::{fs::File, io, path::PathBuf, sync::Arc};

pub(super) trait DesktopDeliveryExt {
    fn start(
        &self,
        data_dir: PathBuf,
        inbox: Option<Arc<dyn NotificationInbox>>,
        maintenance: Option<MaintenanceSource>,
        instance_lock: Arc<File>,
    ) -> io::Result<Completion>;
}
impl DesktopDeliveryExt for DesktopDeliveryService {
    fn start(
        &self,
        data_dir: PathBuf,
        inbox: Option<Arc<dyn NotificationInbox>>,
        maintenance: Option<MaintenanceSource>,
        instance_lock: Arc<File>,
    ) -> io::Result<Completion> {
        self.start_job(move |stop| {
            tokio::spawn(async move {
                // 即使通知来源读取或系统投递已经开始，租约也跟随任务直至收束。
                let _guard = instance_lock;
                if let Err(error) = run_with_inbox(data_dir, inbox, maintenance, stop).await {
                    tracing::warn!(target: "codeagent_observability", kind = ?error.kind(), "desktop notification delivery stopped");
                }
            })
        })
    }
}
#[cfg(test)]
#[path = "../../tests/unit/service/desktop_delivery/tests.rs"]
mod tests;
