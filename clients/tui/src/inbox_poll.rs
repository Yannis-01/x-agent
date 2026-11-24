//! 通知与服务状态使用独立轮询，前台事件不会取消已发出的读取。

use agent_client_sdk::{Client, NotificationPage, ServiceStatus};
use std::time::Duration;
use tokio::{sync::mpsc, time::MissedTickBehavior};

pub(crate) struct Update {
    pub(crate) status: Option<ServiceStatus>,
    pub(crate) notices: Option<NotificationPage>,
}

pub(crate) fn start(client: Client) -> mpsc::Receiver<Update> {
    let (sender, receiver) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut refresh = tokio::time::interval(Duration::from_secs(5));
        refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = sender.closed() => return,
                _ = refresh.tick() => (),
            }
            let (status, notices) = tokio::select! {
                _ = sender.closed() => return,
                result = async { tokio::join!(client.service_status(), client.list_notifications(None, 50)) } => result,
            };
            if sender
                .send(Update {
                    status: status.ok(),
                    notices: notices.ok(),
                })
                .await
                .is_err()
            {
                return;
            }
        }
    });
    receiver
}
