//! 两条输入队列的插入、出队与转移规则。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{Prompt, SubmissionId};

fn queued(sequence: u64, kind: QueueKind, text: &str) -> AcceptedInput {
    AcceptedInput {
        submission_id: SubmissionId::new(format!("instance-s{sequence}")),
        kind,
        sequence,
        prompt: Prompt::text(text),
    }
}

fn texts(queue: &VecDeque<AcceptedInput>) -> Vec<&str> {
    queue
        .iter()
        .map(|input| input.prompt.text.as_str())
        .collect()
}

fn queues(followup: &[(&str, u64)], steer: &[(&str, u64)]) -> InputQueues {
    let mut queues = InputQueues::default();
    for (text, sequence) in followup {
        queues.push(queued(*sequence, QueueKind::Followup, text));
    }
    for (text, sequence) in steer {
        queues.push(queued(*sequence, QueueKind::Steer, text));
    }
    queues
}

/// 请求上的 `steer` 开关映射成两条队列之一。
#[test]
fn the_steer_flag_selects_the_queue() {
    assert_eq!(QueueKind::from_steer(true), QueueKind::Steer);
    assert_eq!(QueueKind::from_steer(false), QueueKind::Followup);
}

/// 入队按调度语义路由，回执位置按目标队列计算。
#[test]
fn push_routes_by_kind_and_reports_the_position() {
    let mut queues = InputQueues::default();
    assert_eq!(
        queues.push(queued(1, QueueKind::Followup, "queued")),
        1,
        "the first queued input takes position 1"
    );
    assert_eq!(
        queues.push(queued(2, QueueKind::Steer, "steer")),
        1,
        "the steer queue counts its own length"
    );
    assert_eq!(queues.push(queued(3, QueueKind::Steer, "steer again")), 2);
    assert_eq!(queues.len(QueueKind::Followup), 1);
    assert_eq!(queues.len(QueueKind::Steer), 2);
}

/// 取出插队输入后队列清空，返回顺序保持受理顺序，排队输入不受影响。
#[test]
fn take_steer_drains_in_acceptance_order() {
    let mut queues = queues(&[("queued", 3)], &[("first", 1), ("second", 2)]);

    let taken = queues.take_steer();

    assert_eq!(
        taken
            .iter()
            .map(|input| input.prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert!(queues.steer.is_empty(), "the steer queue is drained");
    assert_eq!(texts(&queues.followup), ["queued"]);
}

/// 队列为空时取出没有副作用，可以重复调用。
#[test]
fn take_steer_is_idempotent_when_empty() {
    let mut queues = InputQueues::default();
    assert!(queues.take_steer().is_empty());
    assert!(queues.take_steer().is_empty());
}

/// 只有第一条插队输入转入排队队列：它触发下一轮 Run，其余继续等待注入。
#[test]
fn requeue_first_steer_moves_only_the_head() {
    let mut queues = queues(&[], &[("first", 1), ("second", 2)]);

    queues.requeue_first_steer();

    assert_eq!(texts(&queues.followup), ["first"]);
    assert_eq!(texts(&queues.steer), ["second"]);
    assert_eq!(
        queues.followup[0].kind,
        QueueKind::Followup,
        "a moved input is scheduled as a follow-up"
    );
    assert_eq!(
        queues.followup[0].submission_id.as_str(),
        "instance-s1",
        "the receipt identity is preserved"
    );
}

/// 转移按受理序号插入，与已有排队输入保持同一条 FIFO。
#[test]
fn requeue_first_steer_keeps_acceptance_order() {
    let mut queues = queues(&[("before", 1), ("after", 3)], &[("steer", 2)]);

    queues.requeue_first_steer();

    assert_eq!(
        texts(&queues.followup),
        ["before", "steer", "after"],
        "the steer input keeps its acceptance position"
    );
}

/// 插队队列为空时转移没有副作用。
#[test]
fn requeue_first_steer_without_steers_keeps_the_queue() {
    let mut queues = queues(&[("queued", 1)], &[]);

    queues.requeue_first_steer();

    assert_eq!(texts(&queues.followup), ["queued"]);
    assert!(queues.steer.is_empty());
}

/// 结算时取出两条队列的全部输入，按受理顺序排列。
#[test]
fn drain_all_merges_in_acceptance_order() {
    let mut queues = queues(
        &[("queued", 2), ("queued later", 4)],
        &[("steer", 1), ("steer later", 3)],
    );

    let drained = queues.drain_all();

    assert_eq!(
        drained
            .iter()
            .map(|input| input.prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["steer", "queued", "steer later", "queued later"]
    );
    assert!(queues.followup.is_empty());
    assert!(queues.steer.is_empty());
}

/// 等待者查询覆盖两条队列。
#[test]
fn contains_searches_both_queues() {
    let queues = queues(&[("queued", 3)], &[("steer", 1)]);

    assert!(queues.contains(&SubmissionId::new("instance-s1")));
    assert!(queues.contains(&SubmissionId::new("instance-s3")));
    assert!(!queues.contains(&SubmissionId::new("instance-s2")));
}
