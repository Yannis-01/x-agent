//! 手动检查只探测已配置的回环模型，报告不包含端点、模型名称或凭据。

use super::{CheckStatus, Context, OwnedSemaphorePermit, Report};
use crate::service::{LocalService, model_credentials::ModelCredentials};
use codeagent_plugin_model_providers::LoopbackModelProbe;
use core_contracts::ErrorCategory;
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

#[derive(Clone)]
pub(super) struct ModelProbe {
    provider: LoopbackModelProbe,
    credentials: Option<Arc<ModelCredentials>>,
}

impl ModelProbe {
    pub(super) fn for_service(service: &LocalService) -> Option<Self> {
        Some(Self {
            provider: super::super::resolve_manual_model_probe(&service.state)?,
            credentials: service.state.model_credentials.clone(),
        })
    }

    async fn check(&self, budget: Duration, permit: Arc<OwnedSemaphorePermit>) -> CheckStatus {
        if !self.provider.is_active() {
            return CheckStatus::Unavailable;
        }
        let probe = async {
            let active = if let Some(credentials) = &self.credentials {
                if credentials.scope() != hex::encode(self.provider.credential_scope()) {
                    return Err(ErrorCategory::Unavailable);
                }
                let credentials = credentials.clone();
                tokio::task::spawn_blocking(move || {
                    // 系统凭据库读可能晚于 HTTP 时限返回，实际结束前保留检查名额及实例锁。
                    let _permit = permit;
                    credentials.active_health_bearer()
                })
                .await
                .map_err(|_| ErrorCategory::Unavailable)??
            } else {
                None
            };
            self.provider.probe_health(active.as_ref()).await
        };
        match timeout(budget, probe).await {
            Ok(Ok(())) => CheckStatus::Healthy,
            Err(_) | Ok(Err(ErrorCategory::Timeout)) => CheckStatus::TimedOut,
            Ok(Err(_)) => CheckStatus::Unavailable,
        }
    }
}

impl Context {
    pub(super) async fn run_manual(&self, permit: Arc<OwnedSemaphorePermit>) -> Report {
        let model = async {
            let model = self.model.as_ref()?;
            Some(model.check(self.budget, permit.clone()).await)
        };
        // 外部依赖只由手动 POST 探测，维护退出仍执行原有本地就绪检查。
        let (mut report, model_dependency) = tokio::join!(self.run(permit.clone()), model);
        report.model_dependency = model_dependency;
        report
    }
}
