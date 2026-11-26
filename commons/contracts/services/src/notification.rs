use agent_contracts::{
    InboxNotification, NotificationAckReceipt, NotificationInbox, NotificationStoreError,
    OwnerNotificationAck,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct NotificationService(Arc<dyn NotificationInbox>);

impl NotificationService {
    pub fn new(backend: Arc<dyn NotificationInbox>) -> Self {
        Self(backend)
    }
}

impl Service for NotificationService {
    const NAME: &'static str = "codeagent.notifications.inbox";
}

impl NotificationInbox for NotificationService {
    fn check_health(&self) -> Result<(), NotificationStoreError> {
        self.0.check_health()
    }
    fn list(
        &self,
        owner: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError> {
        self.0.list(owner, after, limit)
    }
    fn acknowledge(
        &self,
        command: OwnerNotificationAck<'_>,
    ) -> Result<NotificationAckReceipt, NotificationStoreError> {
        self.0.acknowledge(command)
    }
}
