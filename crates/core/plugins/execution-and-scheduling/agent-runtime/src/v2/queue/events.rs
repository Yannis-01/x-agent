//! 排队区变化的内部事件。
//!
//! Runtime 只发布领域事实：入队后给出排队区快照，出队时给出被取走的输入。对外的
//! 事件名与载荷由宿主（`bootstrap`）投影成 `session.queued_command_snapshot` /
//! `session.queued_command_consumed`，本模块不接触传输类型。
//!
//! 两条队列共用一份快照：快照按受理序号排列，因此插队输入转入排队队列不改变内容，
//! 不产生事件。`is_mute` 的输入（Runtime 自己的任务通知）不进入任何事件。

use super::AcceptedInput;
use crate::v2::envelope::{envelope, public_envelope};
use agent_runtime_contracts::services::execution_and_scheduling::events::EventEnvelope;
use cordis_plugin_sdk::{Event, PluginRunContext};
use serde::{Deserialize, Serialize};

#[cfg(test)]
#[path = "../../../tests/unit/v2/queue/events.rs"]
mod tests;

/// 排队区里的一条输入；快照与消费事件共用同一种条目。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QueuedInput {
    /// 提交标识；与受理回执、取消请求里的 commandUuid 一致。
    pub submission_id: String,
    /// 用户侧文本。
    pub text: String,
    /// 受理时刻（Unix 毫秒）；跨队列转移时保持不变。
    pub queued_at_ms: u64,
}

/// 入队后的排队区全量快照；空列表表示排队区已清空。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QueueSnapshot {
    /// 会话标识。
    pub session_id: String,
    /// 当前排队区，按受理顺序排列。
    pub queue: Vec<QueuedInput>,
}

/// 出队事实：本次从排队区取走的输入，按受理顺序排列。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QueueConsumed {
    /// 会话标识。
    pub session_id: String,
    /// 被取走的输入；`is_mute` 的输入不会出现在这里。
    pub items: Vec<QueuedInput>,
}

/// `agent-runtime/queue.snapshot`：入队后的排队区全量快照。
pub struct QueueSnapshotEvent;

impl Event for QueueSnapshotEvent {
    const NAME: &'static str = "agent-runtime/queue.snapshot";
    type Args = EventEnvelope<QueueSnapshot>;
    type Output = ();
}

/// `agent-runtime/queue.consumed`：一次出队取走的输入。
pub struct QueueConsumedEvent;

impl Event for QueueConsumedEvent {
    const NAME: &'static str = "agent-runtime/queue.consumed";
    type Args = EventEnvelope<QueueConsumed>;
    type Output = ();
}

/// 一次排队区变化要发布的事件；同一次临界区内的变化一起发送。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::v2) enum QueueEvent {
    /// 排队区全量快照。
    Snapshot(QueueSnapshot),
    /// 出队消费事实。
    Consumed(QueueConsumed),
}

/// 把输入的只读引用投影成事件条目；`is_mute` 的输入不对外可见。
fn visible(input: &AcceptedInput) -> Option<QueuedInput> {
    (!input.is_mute).then(|| QueuedInput {
        submission_id: input.submission_id.to_string(),
        text: input.prompt.text.clone(),
        queued_at_ms: input.queued_at_ms,
    })
}

/// 由两条队列的输入构造全量快照：过滤 `is_mute`，按受理序号排序。
pub(in crate::v2) fn snapshot<'a>(
    session_id: &str,
    inputs: impl Iterator<Item = &'a AcceptedInput>,
) -> QueueSnapshot {
    let mut inputs: Vec<&AcceptedInput> = inputs.collect();
    inputs.sort_by_key(|input| input.sequence);
    QueueSnapshot {
        session_id: session_id.to_owned(),
        queue: inputs.into_iter().filter_map(visible).collect(),
    }
}

/// 构造清空后的快照；排队区已空，但客户端需要收到这次变化。
pub(in crate::v2) fn empty_snapshot(session_id: &str) -> QueueSnapshot {
    QueueSnapshot {
        session_id: session_id.to_owned(),
        queue: Vec::new(),
    }
}

/// 由本次出队的输入构造消费事实：过滤 `is_mute`，保持传入的受理顺序。
pub(in crate::v2) fn consumed<'a>(
    session_id: &str,
    inputs: impl IntoIterator<Item = &'a AcceptedInput>,
) -> QueueConsumed {
    QueueConsumed {
        session_id: session_id.to_owned(),
        items: inputs.into_iter().filter_map(visible).collect(),
    }
}

/// 发布一组排队事件；调用方必须已释放实例状态锁。
///
/// 事件属于通知，不参与调度决策；没有监听者或监听方失败都不影响队列本身。调用方
/// 只登记真正发生的变化（可见输入入队、出队或被清空），`emit` 不再二次过滤。
pub(in crate::v2) fn emit(ctx: &PluginRunContext, events: &[QueueEvent]) {
    for event in events {
        // 排队区事实经注册器映射对外发布（读侧翻成 `session.queued_command_*`），
        // 信封可见性设为对外。
        let _ = match event {
            QueueEvent::Snapshot(snapshot) => ctx.emit::<QueueSnapshotEvent>(public_envelope(
                QueueSnapshotEvent::NAME,
                snapshot.session_id.clone(),
                snapshot.clone(),
            )),
            QueueEvent::Consumed(consumed) => ctx.emit::<QueueConsumedEvent>(public_envelope(
                QueueConsumedEvent::NAME,
                consumed.session_id.clone(),
                consumed.clone(),
            )),
        };
    }
}
