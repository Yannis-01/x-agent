//! 托管模式使用系统凭据库发布有界的原生维护凭据，服务器只存令牌摘要。

use super::{maintenance_notice::MaintenanceNotices, scoped_operator_token::ScopedOperatorToken};
use crate::notifications::LIST_PATH;
use axum::http::{HeaderMap, Method, header};
use std::{fs::File, io, net::SocketAddr, sync::Arc};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../../tests/unit/service/maintenance_credentials/tests.rs"]
mod tests;

/// 只能由已校验回环监听范围的中间件添加。
#[derive(Clone)]
pub(crate) struct MaintenanceOperator;

#[derive(Clone)]
pub(super) struct MaintenanceCredentials {
    notices: MaintenanceNotices,
    token: ScopedOperatorToken,
}

impl MaintenanceCredentials {
    pub(super) fn new(address: SocketAddr, notices: MaintenanceNotices, lease: Arc<File>) -> Self {
        Self {
            notices,
            token: ScopedOperatorToken::new(address, lease),
        }
    }

    pub(super) fn authorizes(&self, method: &Method, path: &str, headers: &HeaderMap) -> bool {
        let allowed = match *method {
            Method::GET => matches!(path, "/api/v1/status" | LIST_PATH),
            Method::POST => self
                .notices
                .current()
                .is_some_and(|notice| notice.acknowledgement_path() == path),
            _ => false,
        };
        allowed
            && !headers.contains_key(header::ORIGIN)
            && !headers
                .keys()
                .any(|name| name.as_str().starts_with("sec-fetch-"))
            && self.token.authorizes(headers)
    }

    pub(super) async fn refresh_when_needed(
        self,
        startup_maintenance: bool,
        mut stop_primary: watch::Receiver<bool>,
        mut stop: watch::Receiver<bool>,
    ) {
        if !startup_maintenance {
            // 健康服务不发布维护令牌。主库停写后无需读取设备凭据即可进入运维入口。
            tokio::select! {
                biased;
                _ = stop.wait_for(|stopping| *stopping) => return,
                result = stop_primary.wait_for(|stopping| *stopping) => {
                    if result.is_err() {
                        return;
                    }
                }
            }
        }
        self.token
            .refresh(
                stop,
                "maintenance",
                Arc::new(|address, value, expiry| {
                    agent_local_credentials::save_maintenance_token(address, value, expiry)
                        .map_err(io::Error::other)
                }),
            )
            .await;
    }
}
