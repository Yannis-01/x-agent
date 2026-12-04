//! 验证桌面投递由代次收束，退役不会放掉已开始读写所需的租约。

use super::*;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};
use sdk_integration_contracts::{
    InboxNotification, NotificationAckReceipt, NotificationInbox, NotificationStoreError,
    OwnerNotificationAck,
};
use std::sync::Mutex;
use tokio::sync::{oneshot, watch};

struct BlockingInbox {
    entered: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl NotificationInbox for BlockingInbox {
    fn check_health(&self) -> Result<(), NotificationStoreError> {
        Ok(())
    }

    fn list(
        &self,
        _: &str,
        _: Option<&str>,
        _: u32,
    ) -> Result<Vec<InboxNotification>, NotificationStoreError> {
        self.entered
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(())
            .unwrap();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        Ok(Vec::new())
    }

    fn acknowledge(
        &self,
        _: OwnerNotificationAck<'_>,
    ) -> Result<NotificationAckReceipt, NotificationStoreError> {
        unreachable!("本机通知投递不能确认业务通知")
    }
}

#[tokio::test]
async fn desktop_delivery_retirement_waits_for_an_admitted_poll_and_holds_the_lease() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (_shutdown, signal) = watch::channel(false);
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(DesktopDeliveryPlugin, signal).unwrap())
        .await
        .unwrap();
    let service = ctx.get::<DesktopDeliveryService>().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let lease = Arc::new(tempfile::tempfile().unwrap());
    let live = Arc::downgrade(&lease);
    let (entered, polling) = oneshot::channel();
    let (allow_finish, release) = std::sync::mpsc::channel();
    let inbox = Arc::new(BlockingInbox {
        entered: Mutex::new(Some(entered)),
        release: Mutex::new(release),
    });
    let completion = service
        .call(|service, _| service.start(temp.path().to_path_buf(), Some(inbox), None, lease))
        .unwrap()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), polling)
        .await
        .unwrap()
        .unwrap();
    service
        .call(|service, _| {
            assert!(
                service
                    .start(
                        temp.path().to_path_buf(),
                        None,
                        None,
                        Arc::new(tempfile::tempfile().unwrap()),
                    )
                    .is_err()
            );
        })
        .unwrap();

    let observer = fiber.clone();
    let revision = observer.state().revision;
    let closing = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        observer.wait_state(revision),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!closing.is_finished());
    assert!(live.upgrade().is_some());
    allow_finish.send(()).unwrap();
    assert!(closing.await.unwrap().cleanup_failures.is_empty());
    assert!(completion.await.is_ok());
    assert!(live.upgrade().is_none());
}
