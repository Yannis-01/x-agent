//! 桌面通知轮询由发布它的代次管理，系统投递和日志仍使用原适配器。

use super::cooperative_jobs::{Completion, CooperativeJobs};
use crate::desktop_notifications::{MaintenanceSource, run_with_inbox};
use agent_contracts::NotificationInbox;
use cordis_kernel::{ApplyContext, InjectSpec, Plugin, ResourceError, Service};
use std::{
    convert::Infallible,
    fs::File,
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::watch;

pub(super) struct DesktopDeliveryService {
    jobs: CooperativeJobs,
    started: AtomicBool,
}

impl Service for DesktopDeliveryService {
    const NAME: &'static str = "codeagent.notifications.desktop-delivery";
}

impl DesktopDeliveryService {
    pub(super) fn start(
        &self,
        data_dir: PathBuf,
        inbox: Option<Arc<dyn NotificationInbox>>,
        maintenance: Option<MaintenanceSource>,
        instance_lock: Arc<File>,
    ) -> io::Result<Completion> {
        // 同一代次只启动一个投递循环，记录文件始终由一个任务写入。
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(io::Error::other("desktop delivery already started"));
        }
        self.jobs.start(move |stop| {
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

pub(super) struct DesktopDeliveryPlugin;

impl Plugin for DesktopDeliveryPlugin {
    type Config = watch::Receiver<bool>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        DesktopDeliveryService::NAME
    }

    fn prepare(&self, signal: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(signal)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: ApplyContext, shutdown: &Self::Input) -> Result<(), ResourceError> {
        let service = Arc::new(DesktopDeliveryService {
            jobs: CooperativeJobs::new(ctx.cancellation(), shutdown.clone()),
            started: AtomicBool::new(false),
        });
        let retired = service.clone();
        ctx.effect(move || async move { retired.jobs.close().await })?;
        ctx.provide(service)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/desktop_delivery/tests.rs"]
mod tests;
