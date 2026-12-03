use sdk_integration_contracts::{
    InboxNotification, NotificationAckReceipt, NotificationInbox, NotificationStoreError,
    OwnerNotificationAck,
};

use sdk_integration_contracts::services::NotificationService;

use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, ResourceError, Service,
};

use std::{convert::Infallible, sync::Arc};

struct ManagedNotification {
    backend: Arc<dyn NotificationInbox>,
    cancellation: GenerationCancellation,
}

impl ManagedNotification {
    fn check_generation(&self) -> Result<(), NotificationStoreError> {
        if self.cancellation.is_cancelled() {
            return Err(NotificationStoreError::Unavailable);
        }
        Ok(())
    }
}

impl NotificationInbox for ManagedNotification {
    fn check_health(&self) -> Result<(), NotificationStoreError> {
        self.check_generation()?;
        self.backend.check_health()?;
        self.check_generation()
    }

    fn list(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError> {
        self.check_health()?;
        let page = self.backend.list(owner, after, limit)?;
        self.check_health()?;
        Ok(page)
    }

    fn acknowledge(
        &self,
        command: OwnerNotificationAck<'_>,
    ) -> Result<NotificationAckReceipt, NotificationStoreError> {
        // 首次接纳前检查代次。已提交的确认必须返回原回执。
        self.check_health()?;
        self.backend.acknowledge(command)
    }
}

pub struct NotificationPlugin;

impl Plugin for NotificationPlugin {
    type Config = Arc<dyn NotificationInbox>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        NotificationService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        backend: &Self::Input,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(NotificationService::new(Arc::new(
            ManagedNotification {
                backend: backend.clone(),
                cancellation: ctx.cancellation(),
            },
        ))))?;
        Ok(())
    }
}
