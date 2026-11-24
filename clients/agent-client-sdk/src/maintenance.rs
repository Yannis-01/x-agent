//! 托管维护凭据只访问状态与通知接口，连接不查询通用能力。

use crate::{
    ClientError, NotificationAckReceipt, NotificationAcknowledgement, NotificationPage,
    ServiceStatus, transport::LoopbackTransport,
};
use http::Method;
use std::net::SocketAddr;

pub struct MaintenanceClient {
    transport: LoopbackTransport,
}

impl MaintenanceClient {
    pub fn connect(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        Ok(Self {
            transport: LoopbackTransport::new(address, Some(token))?,
        })
    }

    pub async fn service_status(&self) -> Result<ServiceStatus, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/status", None)
            .await
    }

    pub async fn list_notifications(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<NotificationPage, ClientError> {
        self.transport.list_notifications(after, limit).await
    }

    pub async fn acknowledge_notification(
        &self,
        id: &str,
        input: &NotificationAcknowledgement,
    ) -> Result<NotificationAckReceipt, ClientError> {
        self.transport.acknowledge_notification(id, input).await
    }
}
