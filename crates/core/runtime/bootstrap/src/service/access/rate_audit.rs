//! 限流诊断只记录可信认证上下文及去敏令牌桶证据。

use super::{LocalAccess, RequestIdentity};
use crate::observability::{LOCAL_SECURITY_TARGET, trace_id};
use crate::service::rate_limit::Exhaustion;
use axum::{extract::FromRequestParts, extract::RawPathParams, http::request::Parts};
use codeagent_plugin_session_management::storage::RateLimitRejectionAudit;
use sha2::{Digest, Sha256};

#[derive(Default)]
pub(super) struct ResourceScope {
    session: Option<String>,
    turn: Option<String>,
    plugin: Option<String>,
}

impl ResourceScope {
    pub(super) fn for_session(session: &str) -> Self {
        Self {
            session: Some(session.to_owned()),
            ..Self::default()
        }
    }

    pub(super) async fn from_http(parts: &mut Parts) -> Self {
        let Ok(path) = RawPathParams::from_request_parts(parts, &()).await else {
            return Self::default();
        };
        let find = |key| {
            path.iter()
                .find(|(name, value)| {
                    *name == key && value.len() <= 256 && !value.chars().any(char::is_control)
                })
                .map(|(_, value)| value.to_owned())
        };
        Self {
            session: find("session_id"),
            turn: find("turn_id"),
            plugin: find("plugin_id"),
        }
    }
}

pub(super) fn log(sample: &Exhaustion, channel: &'static str) {
    tracing::warn!(
        target: LOCAL_SECURITY_TARGET,
        channel,
        decision = "denied",
        capacity = sample.capacity,
        remaining_millitokens = sample.remaining_millitokens,
        refill_per_second = sample.refill_per_second,
        retry_after_seconds = sample.retry_after,
        "local write rate limit reached"
    );
}

impl LocalAccess {
    pub(super) fn schedule_rate_audit(
        &self,
        actor: RequestIdentity,
        scope: ResourceScope,
        sample: Exhaustion,
        channel: &'static str,
        maintenance_allowed: bool,
    ) {
        // 拒绝响应不等待 SQLite。持久写入仍使用实例锁和可排空许可。
        if let Some(record) =
            self.rate_audit_task(actor, scope, sample, channel, maintenance_allowed)
        {
            drop(tokio::task::spawn_blocking(record));
        }
    }

    fn rate_audit_task(
        &self,
        actor: RequestIdentity,
        scope: ResourceScope,
        sample: Exhaustion,
        channel: &'static str,
        maintenance_allowed: bool,
    ) -> Option<impl FnOnce() + Send + 'static> {
        let store = self.state.storage.clone()?;
        // 最多一条审计等待写锁，后续关键拒绝仍有本机结构化日志。
        let inflight = self.rate_audit_inflight.clone().try_acquire_owned().ok()?;
        let permit = if maintenance_allowed {
            self.admit_emergency_write()?
        } else {
            self.business_writes.admit()?
        };
        let lease = self.instance_lease();
        let trace = trace_id(&tracing::Span::current());
        let occurred_unix_seconds = time::OffsetDateTime::now_utc().unix_timestamp();
        Some(move || {
            let _permit = permit;
            let _lease = lease;
            let _inflight = inflight;
            let (owner_id, device_id) = match &actor {
                RequestIdentity::Launcher => ("local-user", None),
                RequestIdentity::Device {
                    owner_id,
                    device_id,
                } => (owner_id.as_str(), Some(device_id.as_str())),
            };
            let mut nonce = [0; 16];
            if getrandom::fill(&mut nonce).is_err() {
                tracing::warn!(target: LOCAL_SECURITY_TARGET, channel, "rate limit audit identity unavailable");
                return;
            }
            let id = format!("rate-limit:{}", hex::encode(nonce));
            // Audit 只保留固定数值证据的摘要，身份字段来自已认证请求。
            let mut digest = Sha256::new();
            for value in [
                sample.capacity,
                sample.remaining_millitokens,
                sample.refill_per_second,
                sample.retry_after,
            ] {
                digest.update(value.to_be_bytes());
            }
            let details_digest = hex::encode(digest.finalize());
            if store
                .record_rate_limit_rejection(RateLimitRejectionAudit {
                    id: &id,
                    trace_id: trace.as_deref().unwrap_or(&id),
                    occurred_unix_seconds,
                    owner_id,
                    device_id,
                    channel,
                    session_id: scope.session.as_deref(),
                    turn_id: scope.turn.as_deref(),
                    plugin_id: scope.plugin.as_deref(),
                    details_digest: &details_digest,
                })
                .is_err()
            {
                // 写入审计失败仍保留本机信号，原拒绝结果与重试窗口独立。
                tracing::warn!(target: LOCAL_SECURITY_TARGET, channel, "rate limit audit unavailable");
            }
        })
    }
}
