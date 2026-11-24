//! 本机维护只调用状态、当前告警与确认入口，交互过程中没有业务会话缓存。

use crate::{
    Result,
    command::{Command, request_id},
    screen::safe_line,
};
use agent_client_sdk::{
    ClientError, InboxNotification, MaintenanceClient, NotificationAcknowledgement,
};
use std::{
    future::Future,
    io::{self, Write},
    net::SocketAddr,
};
use tokio::sync::mpsc;

#[cfg(test)]
#[path = "../tests/unit/maintenance/tests.rs"]
mod tests;

const HELP: &str = "/status 查看服务状态，/notifications 查看当前维护告警，\n\
                    /notification-read <通知 ID> 确认已读，/quit 退出。";
pub(crate) const STORAGE_FAULT_NOTICE: &str =
    "P1 主存储异常，服务已进入只读维护。检查本机存储和备份后重启服务。";

pub(crate) async fn connect(address: SocketAddr) -> Result<MaintenanceClient> {
    // 每次实际调用重新加载短期令牌，系统凭据轮换后无须重启终端。
    let token =
        tokio::task::spawn_blocking(move || agent_local_credentials::maintenance_token(address))
            .await??
            .ok_or("系统凭据库中没有该服务的有效维护凭据。")?;
    Ok(MaintenanceClient::connect(address, token.as_str())?)
}

pub(crate) async fn interact<F: Future<Output = Result<MaintenanceClient>>>(
    input: &mut mpsc::Receiver<io::Result<String>>,
    output: &mut impl Write,
    connect: impl Fn() -> F,
) -> Result<()> {
    show_status(&connect().await?, output).await?;
    writeln!(output, "{HELP}")?;
    output.flush()?;
    let mut notice = Notice::default();
    while let Some(line) = input.recv().await {
        let line = line?;
        let result = match Command::parse(&line) {
            Ok(Command::Quit) => return Ok(()),
            Ok(Command::Empty) => continue,
            Ok(Command::Help) => writeln!(output, "{HELP}").map_err(Into::into),
            Ok(Command::Status) => match connect().await {
                Ok(client) => show_status(&client, output).await,
                Err(error) => Err(error),
            },
            Ok(Command::Notifications(false)) => match connect().await {
                Ok(client) => notice.show(&client, output).await,
                Err(error) => Err(error),
            },
            Ok(Command::ReadNotification(id)) if notice.has_viewed(id) => match connect().await {
                Ok(client) => notice.acknowledge(&client, id, output).await,
                Err(error) => Err(error),
            },
            Ok(Command::ReadNotification(_)) => {
                Err("请先使用 /notifications 查看当前维护告警。".into())
            }
            _ => Err("维护模式仅支持查看状态、查看当前告警及确认已读。".into()),
        };
        if let Err(error) = result {
            writeln!(output, "{}", safe_line(&error.to_string()))?;
        }
        output.flush()?;
    }
    Ok(())
}

async fn show_status(client: &MaintenanceClient, output: &mut impl Write) -> Result<()> {
    let status = client.service_status().await?;
    if status.status != "maintenance" {
        return Err("服务当前未处于维护状态。请重新建立普通会话连接。".into());
    }
    let message = if status.storage_fault.is_some() {
        STORAGE_FAULT_NOTICE
    } else {
        "服务处于只读维护状态。"
    };
    writeln!(output, "{message}")?;
    crate::status::show_service_backup(&status, |line| writeln!(output, "{line}"))?;
    Ok(())
}

#[derive(Default)]
struct Notice {
    viewed: Option<InboxNotification>,
    confirmation: Option<NotificationAcknowledgement>,
}

impl Notice {
    fn has_viewed(&self, id: &str) -> bool {
        self.viewed
            .as_ref()
            .is_some_and(|item| item.notification_id == id)
    }

    async fn show(&mut self, client: &MaintenanceClient, output: &mut impl Write) -> Result<()> {
        let page = client.list_notifications(None, 2).await?;
        let mut items = page.notifications.into_iter();
        let current = items.next();
        if page.next_after.is_some()
            || items.next().is_some()
            || current.as_ref().is_some_and(|item| {
                item.category != "maintenance"
                    || item.session_id.is_some()
                    || item.turn_id.is_some()
            })
        {
            *self = Self::default();
            return Err("服务返回的内容不符合当前维护告警契约。".into());
        }
        let unchanged = self
            .viewed
            .as_ref()
            .zip(current.as_ref())
            .is_some_and(|(old, new)| {
                old.notification_id == new.notification_id
                    && old.event_id == new.event_id
                    && old.resource_version == new.resource_version
            });
        if !unchanged {
            self.confirmation = None;
        }
        self.viewed = current;
        if let Some(item) = &self.viewed {
            writeln!(
                output,
                "{} [{}] {} · {}\n  {}",
                safe_line(&item.notification_id),
                safe_line(&item.severity),
                safe_line(&item.title),
                safe_line(&item.occurred_at),
                safe_line(&item.suggested_action)
            )?;
        } else {
            writeln!(output, "没有待确认的维护告警。")?;
        }
        Ok(())
    }

    async fn acknowledge(
        &mut self,
        client: &MaintenanceClient,
        id: &str,
        output: &mut impl Write,
    ) -> Result<()> {
        let item = self
            .viewed
            .as_ref()
            .filter(|item| item.notification_id == id)
            .ok_or("请先使用 /notifications 查看当前维护告警。")?;
        if self.confirmation.is_none() {
            let request = request_id()?;
            self.confirmation = Some(NotificationAcknowledgement {
                event_id: item.event_id.clone(),
                resource_version: item.resource_version,
                request_id: request.clone(),
                idempotency_key: request,
            });
        }
        // 结果未知时，持有同一告警版本和原请求标识，交由操作者显式重试。
        let command = self
            .confirmation
            .as_ref()
            .expect("maintenance confirmation prepared");
        match client.acknowledge_notification(id, command).await {
            Ok(_) => {
                *self = Self::default();
                writeln!(output, "维护告警已确认已读。")?;
                Ok(())
            }
            Err(error) => {
                let status = match &error {
                    ClientError::Api(problem) => Some(problem.status),
                    ClientError::HttpStatus(status) => Some(*status),
                    _ => None,
                };
                if matches!(status, Some(400 | 403 | 404 | 409)) {
                    *self = Self::default();
                    writeln!(output, "请重新使用 /notifications 查看当前维护告警。")?;
                }
                Err(error.into())
            }
        }
    }
}
