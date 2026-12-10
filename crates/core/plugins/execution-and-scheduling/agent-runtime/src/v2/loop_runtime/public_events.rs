use core_contracts::CancellationToken;
use core_runtime_services::event_scopes::EventScopeBinding;
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static PUBLICATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) struct ScopeLease(pub EventScopeBinding);

impl Drop for ScopeLease {
    fn drop(&mut self) {
        self.0.close();
    }
}

pub(in crate::v2) fn publish(
    scope: Option<&EventScopeBinding>,
    cancellation: &CancellationToken,
    context: &cordis_plugin_sdk::PluginRunContext,
    event: core_runtime_services::runtime_public_events::RuntimePublicEvent,
) {
    let Some(scope) = scope else {
        return;
    };
    let issued = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or_default();
    // 系统时钟可能连续返回同一刻，进程内序号保证不同分片不会共用去重键。
    let sequence = PUBLICATION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let key = format!(
        "{}:{issued}:{sequence}",
        scope.origin().execution.as_deref().unwrap_or_default()
    );
    // 沿用宿主的领域投影，避免模型插件依赖公开协议；已绑定来源缺失投影时拒绝继续运行。
    let result = context
        .get::<core_runtime_services::runtime_public_events::RuntimePublicEvents>()
        .map_err(|_| core_contracts::sse_event::EventAppendError::Unavailable)
        .and_then(|service| {
            service
                .call(|service, _| (service.project)(&event))
                .map_err(|_| core_contracts::sse_event::EventAppendError::Unavailable)?
        })
        .and_then(|input| {
            let Some(input) = input else {
                return Ok(());
            };
            let write = || scope.publish_sync(key, issued, input.event_type, input.payload);
            match tokio::runtime::Handle::try_current().map(|handle| handle.runtime_flavor()) {
                Ok(tokio::runtime::RuntimeFlavor::MultiThread) => {
                    tokio::task::block_in_place(write)
                }
                _ => write(),
            }
            .map(|_| ())
        });
    if result.is_err() {
        // 已公开的增量必须能回放；落盘未确认时停止本次执行，避免继续产生客户端无法恢复的内容。
        cancellation.cancel();
        tracing::warn!(target: super::LOG_TARGET, "public_event_persistence_failed");
    }
}
