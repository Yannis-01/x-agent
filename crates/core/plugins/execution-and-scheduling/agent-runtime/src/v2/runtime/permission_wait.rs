//! 权限等待：监听审批插件的 `permission-approval/request.asked` 和
//! `permission-approval/request.resolved` 通知，把会话实例切到 `Pending`（对外 `requires_action`），
//! 并在该会话的待审批请求全部结束后恢复运行。
//!
//! 事件由审批插件在提交审批事实后发出；Runtime 只消费通知，不读取或缓存审批记录。
//! 请求结束事件到达时向审批插件查询该会话剩余的待审批数量：归零说明等待结束，否则继续保持
//! `Pending`。计数与状态迁移之间可能又有新的请求，实例用本地序号复核。

use super::*;
use cordis_plugin_sdk::{Context, Listener, ListenerOptions};
use permission_contracts::events::{PermissionRequestAsked, PermissionRequestResolved};
use permission_contracts::{CountPendingPermissionAsks, PendingPermissionAsksService};

/// 注册权限等待监听器；监听句柄由本插件代次持有，代次退役时随上下文撤销。
pub(in crate::v2) fn register<F>(
    ctx: PluginRunContext,
    directory: AgentRegistryHandle<F::Handle>,
) -> Result<(), AgentError>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
{
    // 请求提出是同步通知：立即置为等待，避免结束事件先到导致状态抖动。
    let asked = Arc::clone(&directory);
    ctx.on(
        Listener::<PermissionRequestAsked>::observer_sync(move |_, event| {
            // 没有会话归属的请求不属于任何实例。
            if let Some(instance) = event
                .session_id
                .as_deref()
                .and_then(|session_id| instance_for(&asked, session_id))
            {
                instance.note_permission_asked(&event.properties.request_id);
            }
            Ok(())
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;

    // 请求结束通知要查询剩余数量：异步处理，查询失败时保持等待，等下一次结束通知重试。
    // 审批插件可能在 Runtime 之后挂载，因此按调用时刻从根目录动态查找服务，
    // 不用 apply 阶段固定的依赖绑定。
    let replied = Arc::clone(&directory);
    let lookup = ctx.context().root();
    ctx.on(
        Listener::<PermissionRequestResolved>::observer(move |_, event| {
            let lookup = lookup.clone();
            let waiting = event.session_id.clone().and_then(|session_id| {
                let instance = instance_for(&replied, &session_id)?;
                let observed = instance.permission_wait_snapshot(&event.properties.request_id)?;
                Some((session_id, instance, observed))
            });
            async move {
                let Some((session_id, instance, observed)) = waiting else {
                    return Ok(());
                };
                if count_pending_asks(&lookup, &session_id).await == Some(0) {
                    instance.finish_permission_wait(observed);
                }
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;
    Ok(())
}

/// 按会话找出当前代次的实例；事件可能来自没有实例的会话。
fn instance_for<H: LoopHandle + 'static>(
    directory: &AgentRegistryHandle<H>,
    session_id: &str,
) -> Option<Arc<AgentInstance<H>>> {
    directory
        .lock()
        .unwrap()
        .entries
        .get(&SessionId::from(session_id))
        .cloned()
}

/// 从根目录查询会话剩余的待审批数量；服务缺失或查询失败返回 `None`。
async fn count_pending_asks(ctx: &Context, session_id: &str) -> Option<usize> {
    let service = match ctx.get::<PendingPermissionAsksService>() {
        Ok(service) => service,
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "pending permission asks service unavailable",
                session_id = &session_id,
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id,
                "error.type" = error.code(),
                "pending permission asks service unavailable"
            );
            return None;
        }
    };
    let session = session_id.to_owned();
    let result = service
        .call_async(
            |service, _| async move { service.count_pending_permission_asks(session).await },
        )
        .await;
    match result {
        Ok(Ok(count)) => Some(count),
        Ok(Err(_)) => {
            agent_telemetry::event!(
                Warn,
                "pending permission asks count failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id,
                "error.type" = "unavailable",
                "pending permission asks count failed"
            );
            None
        }
        Err(_) => {
            agent_telemetry::event!(
                Warn,
                "pending permission asks service call failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id,
                "error.type" = "service_call_failed",
                "pending permission asks service call failed"
            );
            None
        }
    }
}
