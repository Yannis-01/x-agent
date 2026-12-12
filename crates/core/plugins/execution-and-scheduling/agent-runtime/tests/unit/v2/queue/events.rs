//! 排队事件的投影规则：可见性、受理顺序与字段映射。

use super::*;
use crate::v2::queue::{AcceptedInput, QueueKind};
use agent_runtime_contracts::execution_and_scheduling::{Prompt, SubmissionId};

fn input(sequence: u64, kind: QueueKind, text: &str, is_mute: bool) -> AcceptedInput {
    AcceptedInput {
        principal: None,
        submission_id: SubmissionId::new(format!("instance-s{sequence}")),
        kind,
        sequence,
        is_mute,
        prompt: Prompt::text(text),
        origin: agent_runtime_contracts::execution_and_scheduling::InputOrigin::User,
        limits: agent_runtime_contracts::execution_and_scheduling::LoopLimits::default(),
        queued_at_ms: 1_700_000_000_000 + sequence,
    }
}

/// 两条队列的输入合并成一份快照，按受理序号而不是队列归属排列。
#[test]
fn snapshot_merges_both_queues_in_acceptance_order() {
    let followup = [
        input(1, QueueKind::Followup, "before", false),
        input(3, QueueKind::Followup, "after", false),
    ];
    let steer = [input(2, QueueKind::Steer, "steer", false)];

    let snapshot = snapshot("session-1", followup.iter().chain(steer.iter()));

    assert_eq!(snapshot.session_id, "session-1");
    assert_eq!(
        snapshot
            .queue
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["before", "steer", "after"]
    );
    assert_eq!(snapshot.queue[1].submission_id, "instance-s2");
    assert_eq!(snapshot.queue[1].queued_at_ms, 1_700_000_000_002);
}

/// Runtime 自己产生的任务通知不进入快照，客户端看不到内部文本。
#[test]
fn snapshot_skips_runtime_generated_inputs() {
    let inputs = [
        input(1, QueueKind::Steer, "visible", false),
        input(2, QueueKind::Steer, "[task.notification] done", true),
    ];

    let snapshot = snapshot("session-1", inputs.iter());

    assert_eq!(
        snapshot
            .queue
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["visible"]
    );
}

/// 出队事实保持受理顺序，并跳过被消费的旁路输入。
#[test]
fn consumed_keeps_order_and_skips_muted_inputs() {
    let inputs = [
        input(1, QueueKind::Steer, "first", false),
        input(2, QueueKind::Steer, "[task.notification] done", true),
        input(3, QueueKind::Steer, "second", false),
    ];

    let consumed = consumed("session-1", inputs.iter());

    assert_eq!(consumed.session_id, "session-1");
    assert_eq!(
        consumed
            .items
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
}

/// 清空后的快照没有条目，但会话标识仍然保留。
#[test]
fn empty_snapshot_has_no_items() {
    let snapshot = empty_snapshot("session-1");

    assert_eq!(snapshot.session_id, "session-1");
    assert!(snapshot.queue.is_empty());
}
