//! 权限等待：监听审批插件的 `permission.asked` / `permission.replied` 通知，把会话实例
//! 切到 `Pending`（对外 `requires_action`），并在该会话的待审批请求全部回复后恢复运行。
//!
//! 事件由审批插件在提交审批事实后发出；Runtime 只消费通知，不读取或缓存审批记录。
//! `permission.replied` 到达时向审批插件查询该会话剩余的待审批数量：归零说明等待结束，
//! 否则继续保持 `Pending`。计数与状态迁移之间可能又有新的 ask，实例用本地序号复核。

use super::*;
use cordis_plugin_sdk::{Context, Listener, ListenerOptions};
use permission_contracts::events::{PermissionAsked, PermissionReplied};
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
    // ask 是同步通知：立即置为等待，避免回复事件先到导致状态抖动。
    let asked = Arc::clone(&directory);
    ctx.on(
        Listener::<PermissionAsked>::observer_sync(move |_, properties| {
            if let Some(instance) = instance_for(&asked, &properties.session_id) {
                instance.note_permission_asked();
            }
            Ok(())
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;

    // 回复通知要查询剩余数量：异步处理，查询失败时保持等待，等下一次回复重试。
    // 审批插件可能在 Runtime 之后挂载，因此按调用时刻从根目录动态查找服务，
    // 不用 apply 阶段固定的依赖绑定。
    let replied = Arc::clone(&directory);
    let lookup = ctx.context().root();
    ctx.on(
        Listener::<PermissionReplied>::observer(move |_, properties| {
            let replied = Arc::clone(&replied);
            let lookup = lookup.clone();
            async move {
                let Some(instance) = instance_for(&replied, &properties.session_id) else {
                    return Ok(());
                };
                // 已经恢复运行或不在等待态时不再查询，避免无意义地访问审批存储。
                if !instance.is_awaiting_permission() {
                    return Ok(());
                }
                let observed = instance.permission_wait_epoch();
                if count_pending_asks(&lookup, &properties.session_id).await == Some(0) {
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
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id,
                error = %error,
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
        Ok(Err(error)) => {
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id,
                error = ?error,
                "pending permission asks count failed"
            );
            None
        }
        Err(error) => {
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id,
                error = %error,
                "pending permission asks service call failed"
            );
            None
        }
    }
}
