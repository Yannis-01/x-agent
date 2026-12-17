//! 排队（followup）输入队列的插入、出队与转移规则。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopLimits, Prompt, SubmissionId,
};

fn queued(sequence: u64, kind: QueueKind, text: &str) -> AcceptedInput {
    AcceptedInput {
        principal: None,
        submission_id: SubmissionId::new(format!("instance-s{sequence}")),
        kind,
        sequence,
        is_mute: false,
        prompt: Prompt::text(text),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
        queued_at_ms: 1_700_000_000_000 + sequence,
    }
}

fn texts(queue: &FollowupQueue) -> Vec<&str> {
    queue
        .queue
        .iter()
        .map(|input| input.prompt.text.as_str())
        .collect()
}

/// 请求上的 `steer` 开关映射成两条队列之一。
#[test]
fn the_steer_flag_selects_the_queue() {
    assert_eq!(QueueKind::from_steer(true), QueueKind::Steer);
    assert_eq!(QueueKind::from_steer(false), QueueKind::Followup);
}

/// 入队返回队列位置（1 起），长度随入队递增。
#[test]
fn push_reports_the_position() {
    let mut queue = FollowupQueue::default();

    assert_eq!(queue.push(queued(1, QueueKind::Followup, "first")), 1);
    assert_eq!(queue.push(queued(2, QueueKind::Followup, "second")), 2);
    assert_eq!(queue.len(), 2);
    assert!(!queue.is_empty());
}

/// 出队按受理顺序（FIFO），取空后为空。
#[test]
fn pop_is_first_in_first_out() {
    let mut queue = FollowupQueue::default();
    queue.push(queued(1, QueueKind::Followup, "first"));
    queue.push(queued(2, QueueKind::Followup, "second"));

    assert_eq!(
        queue.pop().map(|input| input.prompt.text),
        Some("first".to_owned())
    );
    assert_eq!(
        queue.pop().map(|input| input.prompt.text),
        Some("second".to_owned())
    );
    assert!(queue.pop().is_none());
    assert!(queue.is_empty());
}

/// 插队输入优先触发下一轮，普通任务相对次序及原始回执不变。
#[test]
fn promotion_preserves_regular_fifo_and_both_receipts() {
    let mut queue = FollowupQueue::default();
    queue.push(queued(1, QueueKind::Followup, "before"));
    queue.push(queued(3, QueueKind::Followup, "after"));

    queue.promote(queued(2, QueueKind::Steer, "steer"));

    assert_eq!(texts(&queue), ["steer", "before", "after"]);
    assert_eq!(
        queue.queue[0].kind,
        QueueKind::Followup,
        "a moved input is scheduled as a follow-up"
    );
    assert_eq!(
        queue.queue[0].submission_id.as_str(),
        "instance-s2",
        "the receipt identity is preserved"
    );
}

/// 取出全部输入后队列清空，返回顺序为受理顺序。
#[test]
fn take_all_drains_in_acceptance_order() {
    let mut queue = FollowupQueue::default();
    queue.push(queued(1, QueueKind::Followup, "first"));
    queue.push(queued(2, QueueKind::Followup, "second"));

    let taken = queue.take_all();

    assert_eq!(
        taken
            .iter()
            .map(|input| input.prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert!(queue.is_empty());
    assert!(queue.take_all().is_empty(), "draining twice is a no-op");
}

/// 等待者查询按提交标识命中。
#[test]
fn contains_finds_queued_inputs() {
    let mut queue = FollowupQueue::default();
    queue.push(queued(3, QueueKind::Followup, "queued"));

    assert!(queue.contains(&SubmissionId::new("instance-s3")));
    assert!(!queue.contains(&SubmissionId::new("instance-s1")));
}
