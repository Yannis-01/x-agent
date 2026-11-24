//! 通过已认证的只读投影显示收件箱，确认版本取自用户已查看的页面。

use super::{Screen, safe_line};
use crate::{Result, command::request_id};
use agent_client_sdk::{
    Client, ClientError, InboxNotification, NotificationAcknowledgement, NotificationPage,
    ServiceStatus,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, Write},
};

const REMEMBERED_EVENTS: usize = 512;

#[cfg(test)]
#[path = "../../tests/unit/screen/notifications/tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct NotificationInbox {
    viewed: Vec<InboxNotification>,
    next: Option<String>,
    seen: VecDeque<String>,
    status: Option<String>,
    commands: BTreeMap<String, NotificationAcknowledgement>,
}

impl<W: Write> Screen<W> {
    pub(crate) fn clear_connection_pins(&mut self) {
        self.approval = Default::default();
        self.notifications.viewed.clear();
        self.notifications.next = None;
        self.notifications.commands.clear();
        self.artifact_page_after = None;
    }

    pub(crate) fn in_maintenance(&self) -> bool {
        self.notifications.status.as_deref() == Some("maintenance")
    }

    pub(crate) fn observe_service_status(&mut self, status: ServiceStatus) -> io::Result<()> {
        let previous = self.notifications.status.replace(status.status.clone());
        if status.storage_fault.is_some() && previous.as_deref() != Some(status.status.as_str()) {
            return self.line(crate::maintenance::STORAGE_FAULT_NOTICE);
        }
        match previous {
            None if status.status == "maintenance" => {
                self.line("服务处于维护状态，业务数据为只读。")
            }
            Some(old) if old != status.status => {
                self.line(&format!("服务状态已更新为 {}。", safe_line(&status.status)))
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn observe_notifications(&mut self, page: NotificationPage) -> io::Result<()> {
        let mut announced = false;
        for item in page.notifications {
            if self.notifications.seen.contains(&item.event_id) {
                continue;
            }
            self.line(&format!(
                "新通知 [{}] {}",
                safe_line(&item.severity),
                safe_line(&item.title)
            ))?;
            self.notifications.seen.push_back(item.event_id);
            if self.notifications.seen.len() > REMEMBERED_EVENTS {
                self.notifications.seen.pop_front();
            }
            announced = true;
        }
        if announced {
            self.line("使用 /notifications 查看待确认通知。")?;
        }
        Ok(())
    }

    pub(crate) async fn show_notifications(&mut self, client: &Client, next: bool) -> Result<()> {
        let after = if next {
            Some(
                self.notifications
                    .next
                    .as_deref()
                    .ok_or("没有下一页通知。")?,
            )
        } else {
            None
        };
        let page = client.list_notifications(after, 50).await?;
        self.notifications.next = page.next_after;
        // 活动状态轮询只播报新事件，不静默替换用户已经查看的确认版本。
        let mut events = BTreeSet::new();
        self.notifications.viewed = page
            .notifications
            .into_iter()
            .filter(|item| events.insert(item.event_id.clone()))
            .collect();
        self.notifications.commands.retain(|id, command| {
            self.notifications.viewed.iter().any(|item| {
                item.notification_id == *id
                    && item.event_id == command.event_id
                    && item.resource_version == command.resource_version
            })
        });
        if self.notifications.viewed.is_empty() {
            self.line("没有待确认通知。")?;
        }
        for item in &self.notifications.viewed {
            let binding = item
                .session_id
                .iter()
                .chain(&item.turn_id)
                .map(|id| safe_line(id))
                .collect::<Vec<_>>()
                .join(" / ");
            writeln!(
                self.output,
                "{} [{}] {} · {}\n  {} {}",
                safe_line(&item.notification_id),
                safe_line(&item.severity),
                safe_line(&item.title),
                safe_line(&item.occurred_at),
                safe_line(&item.suggested_action),
                binding
            )?;
        }
        if self.notifications.next.is_some() {
            self.line("使用 /notifications next 查看下一页。")?;
        }
        Ok(())
    }

    pub(crate) async fn read_notification(&mut self, client: &Client, id: &str) -> Result<()> {
        let item = self
            .notifications
            .viewed
            .iter()
            .find(|item| item.notification_id == id)
            .ok_or("请先使用 /notifications 查看这条通知。")?;
        if !self.notifications.commands.contains_key(id) {
            let request = request_id()?;
            self.notifications.commands.insert(
                id.to_owned(),
                NotificationAcknowledgement {
                    event_id: item.event_id.clone(),
                    resource_version: item.resource_version,
                    request_id: request.clone(),
                    idempotency_key: request,
                },
            );
        }
        let command = &self.notifications.commands[id];
        match client.acknowledge_notification(id, command).await {
            Ok(_) => {
                self.notifications.commands.remove(id);
                self.notifications
                    .viewed
                    .retain(|item| item.notification_id != id);
                self.line("通知已确认已读。")?;
                Ok(())
            }
            Err(error) => {
                if matches!(&error, ClientError::Api(problem) if matches!(problem.status, 400 | 401 | 403 | 404 | 409))
                {
                    self.notifications.commands.remove(id);
                    self.notifications
                        .viewed
                        .retain(|item| item.notification_id != id);
                    self.line("请重新使用 /notifications 查看当前通知。")?;
                }
                Err(error.into())
            }
        }
    }
}
