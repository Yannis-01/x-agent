//! 全局收件箱支持普通客户端及托管维护凭据，无需打开会话。

use super::{CliResult, authentication_missing, print_json};
use agent_client_sdk::{Client, MaintenanceClient, NotificationAcknowledgement};

#[cfg(test)]
#[path = "../../../tests/unit/bin/codeagent_client/notifications/tests.rs"]
mod tests;

pub(super) enum Command {
    List(Option<String>),
    Acknowledge {
        notification_id: String,
        request: NotificationAcknowledgement,
    },
}

impl Command {
    pub(super) fn parse(args: &[&str]) -> CliResult<Self> {
        match args {
            ["list"] => Ok(Self::List(None)),
            ["list", "--after", after] => Ok(Self::List(Some((*after).into()))),
            [
                "acknowledge",
                notification_id,
                event_id,
                request_id,
                key,
                revision,
            ] => {
                let resource_version = revision.parse::<i64>()?;
                if resource_version < 0 {
                    return Err("invalid notification resource version".into());
                }
                Ok(Self::Acknowledge {
                    notification_id: (*notification_id).into(),
                    request: NotificationAcknowledgement {
                        event_id: (*event_id).into(),
                        resource_version,
                        request_id: (*request_id).into(),
                        idempotency_key: (*key).into(),
                    },
                })
            }
            _ => Err("invalid notification command; see --help".into()),
        }
    }

    pub(super) async fn execute(
        self,
        client: &Client,
        allow_maintenance: bool,
        connect_maintenance: impl FnOnce() -> CliResult<Option<MaintenanceClient>>,
    ) -> CliResult<()> {
        if allow_maintenance
            && matches!(&self, Self::Acknowledge { .. })
            && let Some(maintenance) = confirmation_client(client, connect_maintenance).await?
        {
            return self.execute_maintenance(&maintenance).await;
        }
        match self {
            Self::List(after) => {
                print_json(&client.list_notifications(after.as_deref(), 50).await?)
            }
            Self::Acknowledge {
                notification_id,
                request,
            } => print_json(
                &client
                    .acknowledge_notification(&notification_id, &request)
                    .await?,
            ),
        }
    }

    pub(super) async fn execute_maintenance(self, client: &MaintenanceClient) -> CliResult<()> {
        match self {
            Self::List(after) => {
                print_json(&client.list_notifications(after.as_deref(), 50).await?)
            }
            Self::Acknowledge {
                notification_id,
                request,
            } => print_json(
                &client
                    .acknowledge_notification(&notification_id, &request)
                    .await?,
            ),
        }
    }
}

async fn confirmation_client(
    ordinary: &Client,
    connect_maintenance: impl FnOnce() -> CliResult<Option<MaintenanceClient>>,
) -> CliResult<Option<MaintenanceClient>> {
    // 普通凭据在动态停写后可能仍可读。写入前校验服务模式，只在维护时使用专用凭据。
    match ordinary.service_status().await {
        Ok(status) if status.status == "maintenance" => {
            let client =
                connect_maintenance()?.ok_or("managed maintenance credential unavailable")?;
            Ok(Some(client))
        }
        Ok(_) => Ok(None),
        Err(error) if authentication_missing(&error) => {
            // 普通状态查询前若已失去认证，使用专用凭据重新验证维护状态。
            let Some(client) = connect_maintenance()? else {
                return Err(error.into());
            };
            if client.service_status().await?.status != "maintenance" {
                return Err(error.into());
            }
            Ok(Some(client))
        }
        Err(error) => Err(error.into()),
    }
}
