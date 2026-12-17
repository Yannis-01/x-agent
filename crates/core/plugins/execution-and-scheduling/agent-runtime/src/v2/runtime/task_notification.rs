//! 任务通知注入：订阅 `task.notification`，把终态通知组装成一段用户侧文本输入，
//! 投进通知所属会话实例的插队队列。
//!
//! 订阅的正是任务插件发布的那一个 Cordis 事件类型：事件按类型身份路由，发布方与订阅方
//! 必须共用同一个类型，因此这里直接使用 `codeagent-plugin-task-jobs` 的事件定义，而不是
//! 另立一份同名字段的结构。
//!
//! 通知只在**已经有在册实例**时投递：Runtime 不为通知创建实例，因为通知里没有创建
//! 实例所需的模型与工具上下文，也没有调用方等待这条 Run 的报告。实例正在运行时输入
//! 进入插队队列，在下一轮上下文装配时注入；实例空闲时它以新 Run 执行，等同
//! `run_agent(steer = true)`，这条通知因此也能唤醒空闲的会话。
//!
//! 通知是 Runtime 自己产生的输入：受理时标记 `is_mute`，写入会话后客户端按旁路消息处理，
//! 模型的下一轮请求则正常看到这段文本。
//!
//! 投递失败不改变任务侧事实：事件已经结算过，监听器只记日志，不让分发因为一条通知失败
//! 而中断其他订阅方。
//!
//! # 幂等键
//!
//! 每次投递带一个由 [`notification_key`] 派生的确定性标识：同一任务的**同一次结算**重复投递
//! 得到同一个键，实例据此去重；同一任务的**不同结算**得到不同的键，各自独立投递。只按任务
//! 编号派生会让后者全部被当成重复输入丢掉。

use super::*;
use codeagent_plugin_task_jobs::plugin::jobs::{TaskNotification, TaskNotificationProperties};
use cordis_plugin_sdk::{Listener, ListenerOptions};

#[cfg(test)]
#[path = "../../../tests/unit/v2/runtime/task_notification.rs"]
mod tests;

/// 注入文本里摘要保留的最大字符数：超出后只保留尾部，失败原因通常落在末尾。
const SUMMARY_LIMIT: usize = 4_000;

/// 注册任务通知监听器；监听句柄由本插件代次持有，代次退役时随上下文撤销。
///
/// 监听器是全局的：同一进程里可能有多个插件代次，只有拥有该会话实例的代次能在自己的
/// 实例目录里找到实例，因此一次通知只会被投递一次。
pub(in crate::v2) fn register<F>(
    ctx: PluginRunContext,
    directory: AgentRegistryHandle<F::Handle>,
) -> Result<(), AgentError>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
{
    ctx.on(
        Listener::<TaskNotification>::observer_sync(move |_, event| {
            deliver(&directory, &event.properties);
            Ok(())
        })
        .options(ListenerOptions::global()),
    )
    .map_err(|_| AgentError::RuntimeClosed)?;
    Ok(())
}

/// 把一条终态通知投进该会话实例的插队队列。
fn deliver<H: LoopHandle + 'static>(
    directory: &AgentRegistryHandle<H>,
    properties: &TaskNotificationProperties,
) {
    // 前台任务的终态已经作为工具结果同步返回，再注入一次是重复信息。
    if properties.foreground == Some(true) {
        return;
    }
    let session_id = SessionId::from(properties.session_id.as_str());
    let instance = {
        let registry = directory.lock().unwrap();
        registry.entries.get(&session_id).cloned()
    };
    let Some(instance) = instance else {
        // 没有在册实例：这条会话当前没有 Agent 在跑，不为通知创建实例。
        tracing::debug!(
            target: crate::LOG_TARGET,
            session_id = %session_id,
            task_id = %properties.task_id,
            status = %properties.status,
            "task_notification_without_instance"
        );
        return;
    };
    let text = notification_text(properties);
    match instance.accept_muted_input(
        Prompt::text(text),
        QueueKind::Steer,
        core_runtime_services::recovery::notification_id(&notification_key(properties)).into(),
    ) {
        Ok(receipt) => tracing::debug!(
            target: crate::LOG_TARGET,
            session_id = %session_id,
            task_id = %properties.task_id,
            status = %properties.status,
            submission_id = %receipt.submission_id,
            disposition = ?receipt.disposition,
            "task_notification_steered"
        ),
        Err(error) => {
            // 队列满、实例正在关闭或已故障：通知就停在这一次投递上，不重试、不阻塞任务侧。
            tracing::warn!(
                target: crate::LOG_TARGET,
                session_id = %session_id,
                task_id = %properties.task_id,
                status = %properties.status,
                error = ?error,
                "task_notification_dropped"
            );
        }
    }
}

/// 这次投递的幂等键：任务编号加上这次结算的时刻。
///
/// 只取任务编号是不够的：后台子代理每被唤醒一轮都会重新登记、重新结算，同一 `task_id` 因此
/// 会产出多条终态通知。若键里不含结算标识，第二条起就会与上一次投递算出的键相同，被实例按
/// 「重复输入」丢掉（`CancelledBeforeStart`），调用方再也感知不到后续完成。
///
/// 结算时刻由任务注册表随通知一起给出；缺失时退回只取任务编号，保持与旧载荷的兼容。
fn notification_key(properties: &TaskNotificationProperties) -> String {
    match properties.settled_at_ms {
        Some(settled_at) => format!("{}#{settled_at}", properties.task_id),
        None => properties.task_id.clone(),
    }
}

/// 组装模型可读的通知文本。
///
/// 只带任务侧已经确定的事实：编号、终态、形态、用户终止标记、摘要与输出位置。正文不带
/// 第二份指示，模型自己决定是否读取输出文件；摘要超长时保留尾部，避免撑大下一轮请求。
fn notification_text(properties: &TaskNotificationProperties) -> String {
    let mut text = format!(
        "[task.notification] task {} status={}",
        properties.task_id, properties.status
    );
    // `agent_type` 是工具自定义字段，由任务注册表原样透传，契约不再单独建模。
    if let Some(agent_type) = properties
        .attributes
        .get("agent_type")
        .and_then(serde_json::Value::as_str)
        .filter(|kind| !kind.is_empty())
    {
        text.push_str("\nagent_type: ");
        text.push_str(agent_type);
    }
    if properties.cancelled == Some(true) {
        text.push_str("\ncancelled_by_user: true");
    }
    text.push_str("\nsummary:\n");
    text.push_str(&clipped_summary(&properties.summary));
    if !properties.output_file.is_empty() {
        text.push_str("\noutput_file: ");
        text.push_str(&properties.output_file);
    }
    text
}

/// 摘要：空摘要写明“无摘要”，超长时保留尾部并标注截断。
fn clipped_summary(summary: &str) -> String {
    if summary.is_empty() {
        return "(no summary)".to_owned();
    }
    let characters = summary.chars().count();
    if characters <= SUMMARY_LIMIT {
        return summary.to_owned();
    }
    let tail: String = summary.chars().skip(characters - SUMMARY_LIMIT).collect();
    format!("(truncated to the last {SUMMARY_LIMIT} characters)\n{tail}")
}
