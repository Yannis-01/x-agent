//! 插队（steer）输入队列的插入、出队与容量规则。

use super::*;
use crate::v2::queue::QueueKind;
use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopLimits, Prompt, SubmissionId,
};

fn queued(sequence: u64, text: &str) -> AcceptedInput {
    AcceptedInput {
        work_token: None,
        data: std::sync::Arc::new(crate::v2::queue::PromptData {
            options: Default::default(),
            source: session_state_contracts::WorkSource::Client,
            incoming: None,
            principal: None,
            submission_id: SubmissionId::new(format!("instance-s{sequence}")),
            kind: QueueKind::Steer,
            sequence,
            is_mute: false,
            prompt: Prompt::text(text),
            origin: InputOrigin::User,
            limits: LoopLimits::default(),
        }),
    }
}

fn texts(queue: &SteerQueue) -> Vec<&str> {
    queue
        .queue
        .iter()
        .map(|input| input.prompt.text.as_str())
        .collect()
}

/// 入队返回队列位置（1 起），长度随入队递增。
#[test]
fn push_reports_the_position() {
    let mut queue = SteerQueue::default();

    assert_eq!(queue.push(queued(1, "first")), 1);
    assert_eq!(queue.push(queued(2, "second")), 2);
    assert_eq!(queue.len(), 2);
}

/// 取出队首只影响第一条，其余仍等待注入。
#[test]
fn take_first_moves_only_the_head() {
    let mut queue = SteerQueue::default();
    queue.push(queued(1, "first"));
    queue.push(queued(2, "second"));

    assert_eq!(
        queue.take_first().map(|input| input.prompt.text.clone()),
        Some("first".to_owned())
    );
    assert_eq!(texts(&queue), ["second"]);
    assert_eq!(
        queue.take_first().map(|input| input.prompt.text.clone()),
        Some("second".to_owned())
    );
    assert!(queue.take_first().is_none());
}

/// 一次性取出全部插队输入，返回顺序为受理顺序。
#[test]
fn take_all_drains_in_acceptance_order() {
    let mut queue = SteerQueue::default();
    queue.push(queued(1, "first"));
    queue.push(queued(2, "second"));

    let taken = queue.take_all();

    assert_eq!(
        taken
            .iter()
            .map(|input| input.prompt.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert!(queue.take_all().is_empty(), "draining twice is a no-op");
}

/// 等待者查询按提交标识命中。
#[test]
fn contains_finds_queued_inputs() {
    let mut queue = SteerQueue::default();
    queue.push(queued(1, "steer"));

    assert!(queue.contains(&SubmissionId::new("instance-s1")));
    assert!(!queue.contains(&SubmissionId::new("instance-s2")));
}
