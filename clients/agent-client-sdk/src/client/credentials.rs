//! 短期凭据的自助注销以及启动器的设备撤销。

use super::{Client, encode};
use crate::ClientError;
use serde_json::json;

impl Client {
    /// 持久注销本客户端正在使用的短期令牌，其他设备令牌不受影响。
    pub async fn logout(&self) -> Result<(), ClientError> {
        self.transport
            .post_no_content("/api/v1/auth/logout", json!({}))
            .await
    }

    /// 明确确认注销本机设备。服务端仅允许持有原生启动器凭据的调用方执行。
    pub async fn revoke_device(&self, device_id: &str) -> Result<(), ClientError> {
        if device_id.is_empty()
            || device_id.len() > 512
            || device_id.trim() != device_id
            || matches!(device_id, "." | "..")
            || device_id.chars().any(char::is_control)
        {
            return Err(ClientError::Protocol("invalid device identity"));
        }
        let path = format!("/api/v1/auth/devices/{}/revoke", encode(device_id));
        self.transport
            .post_no_content(&path, json!({"confirm": true}))
            .await
    }
}
