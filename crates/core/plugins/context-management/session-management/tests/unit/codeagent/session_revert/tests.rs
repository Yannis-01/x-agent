//! 子代理范围判定的行为：按锚点时刻筛选、递归收集后代、深度上限与端口缺席空操作。
//!
//! 判定依据是子代理任务的 `created_at` 与回退锚点消息的 `timestamp`；替身见
//! `tests/support/subagent_scope_ports.rs`。

use std::sync::Arc;

use chrono::{DateTime, Utc};
use context_management_contracts::SessionId;

use super::{MAX_SCOPE_DEPTH, SubagentScope};
use crate::support::subagent_scope_ports as ports;
use ports::{FakeSubagent, coordination};

/// 测试里的回退锚点：`10:00Z`。
const ANCHOR: &str = "2026-12-14T10:00:00Z";

fn session(id: &str) -> SessionId {
    SessionId::from(id)
}

/// 把 RFC3339 文本解析成时刻，便于按可读时间布置任务。
fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("the test literals are RFC3339")
        .with_timezone(&Utc)
}

/// 子代理端口在场的范围判定器。
fn scope(subagent: &Arc<FakeSubagent>) -> SubagentScope {
    SubagentScope::new().with_coordination(coordination(subagent))
}

/// 只有派发时刻不早于锚点的子会话在范围内。
#[tokio::test]
async fn only_subagents_dispatched_at_or_after_the_anchor_are_in_scope() {
    let subagent = Arc::new(FakeSubagent::new());
    let parent = session("parent");
    subagent.with_task(&parent, "before", at("2026-12-14T09:59:59Z"));
    // 锚点写成 +08:00 的等价时刻：同一个瞬间，必须落在「不早于锚点」这一侧。
    subagent.with_task(&parent, "at-anchor", at("2026-12-14T18:00:00+08:00"));
    subagent.with_task(&parent, "after", at("2026-12-14T10:00:01Z"));

    let children = scope(&subagent)
        .children_after_anchor(&parent, Some(ANCHOR))
        .await;

    assert_eq!(
        children,
        vec![
            super::ChildSession {
                session_id: session("at-anchor"),
                depth: 0_usize,
            },
            super::ChildSession {
                session_id: session("after"),
                depth: 0_usize,
            },
        ]
    );
}

/// 被收起范围的子会话自己派发的子代理也要收进来，深度逐层加一。
#[tokio::test]
async fn descendants_of_an_in_scope_subagent_are_collected_too() {
    let subagent = Arc::new(FakeSubagent::new());
    let parent = session("parent");
    let child = session("child");
    subagent.with_task(&parent, "child", at("2026-12-14T10:10:00Z"));
    subagent.with_task(&child, "grandchild", at("2026-12-14T10:20:00Z"));
    // 孙辈自己还有更早的兄弟：不在锚点之后，不收。
    subagent.with_task(&child, "early-sibling", at("2026-12-14T08:00:00Z"));

    let children = scope(&subagent)
        .children_after_anchor(&parent, Some(ANCHOR))
        .await;
    let listed: Vec<(String, usize)> = children
        .iter()
        .map(|child| (child.session_id.as_str().to_owned(), child.depth))
        .collect();

    assert_eq!(
        listed,
        vec![
            ("child".to_owned(), 0_usize),
            ("grandchild".to_owned(), 1_usize),
        ]
    );
}

/// 递归在深度上限处停下，不进入更深的分支。
#[tokio::test]
async fn the_depth_limit_stops_the_recursion() {
    let subagent = Arc::new(FakeSubagent::new());
    let parent = session("parent");
    let mut previous = parent.clone();
    for depth in 0..=MAX_SCOPE_DEPTH {
        let child = format!("child-{depth}");
        subagent.with_task(&previous, &child, at("2026-12-14T11:00:00Z"));
        previous = session(&child);
    }

    let children = scope(&subagent)
        .children_after_anchor(&parent, Some(ANCHOR))
        .await;

    assert_eq!(
        children.len(),
        MAX_SCOPE_DEPTH,
        "深度上限之外的子会话不再收集"
    );
    assert_eq!(
        children.last().map(|child| child.depth),
        Some(MAX_SCOPE_DEPTH - 1_usize)
    );
}

/// 端口缺席时范围恒为空，不 panic、不写任何东西。
#[tokio::test]
async fn absent_port_makes_the_scope_empty() {
    let subagent = Arc::new(FakeSubagent::new());
    let parent = session("parent");
    subagent.with_task(&parent, "child", at("2026-12-14T11:00:00Z"));

    let children = SubagentScope::new()
        .children_after_anchor(&parent, Some(ANCHOR))
        .await;

    assert!(children.is_empty());
    assert_eq!(subagent.calls(), 0, "端口缺席时不去查询");
}

/// 锚点不可用时返回空范围：没有可信锚点就不猜。
#[tokio::test]
async fn an_unusable_anchor_makes_the_scope_empty() {
    let subagent = Arc::new(FakeSubagent::new());
    let parent = session("parent");
    subagent.with_task(&parent, "child", at("2026-12-14T11:00:00Z"));

    for anchor in [None, Some(""), Some("not-a-timestamp")] {
        let children = scope(&subagent)
            .children_after_anchor(&parent, anchor)
            .await;
        assert!(children.is_empty(), "锚点 {anchor:?} 不应产生范围");
    }
    assert_eq!(subagent.calls(), 0, "锚点不可用时不查询子代理端口");
}
