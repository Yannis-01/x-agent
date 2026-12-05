use crate::{
    AskUserQuestionOutput, PendingQuestion, PendingQuestionStore, QuestionDecision,
    QuestionResultMetadata, QuestionStoreError, QuestionToolResult,
};
use std::collections::BTreeMap;

fn pending(id: &str, session: &str, turn: Option<&str>) -> PendingQuestion {
    PendingQuestion {
        id: id.to_owned(),
        session_id: session.to_owned(),
        directory: "/work".to_owned(),
        owner_id: "owner".to_owned(),
        questions: Vec::new(),
        tool: None,
        agent: None,
        turn_id: turn.map(str::to_owned),
    }
}

fn answered() -> QuestionDecision {
    QuestionDecision::Replied {
        result: QuestionToolResult {
            content: AskUserQuestionOutput {
                questions: Vec::new(),
                answers: BTreeMap::new(),
                annotations: BTreeMap::new(),
            },
            metadata: QuestionResultMetadata::default(),
        },
    }
}

#[test]
fn one_interactive_tool_per_turn() {
    let store = PendingQuestionStore::new();
    store.register(pending("q1", "s1", Some("turn-1"))).unwrap();
    let second = store.register(pending("q2", "s1", Some("turn-1")));
    assert!(matches!(
        second,
        Err(QuestionStoreError::TurnInteractionExists { .. })
    ));
    // 被拒绝的登记不能留下残余记录。
    assert_eq!(store.len(), 1);
}

/// 登记一条提问并完成落库，使其进入“等待用户”的状态。
fn recorded(store: &PendingQuestionStore, id: &str, session: &str, turn: &str) {
    store.register(pending(id, session, Some(turn))).unwrap();
    store.mark_recorded(id);
}

#[test]
fn a_question_is_not_visible_or_answerable_until_it_is_recorded() {
    let store = PendingQuestionStore::new();
    store.register(pending("q1", "s1", Some("turn-1"))).unwrap();

    // 刚登记、尚未向客户端公开：它不出现在待答复列表里，也不接受提交。
    assert!(store.list("owner", None, None).is_empty());
    assert_eq!(
        store.begin_settle("q1").err(),
        Some(QuestionStoreError::NotFound)
    );
    // 但它已经占用了本轮的交互名额。
    assert!(matches!(
        store.register(pending("q2", "s1", Some("turn-1"))),
        Err(QuestionStoreError::TurnInteractionExists { .. })
    ));

    // 公开之后，提问开始等待用户。
    store.mark_recorded("q1");
    assert_eq!(store.list("owner", None, None).len(), 1);
    assert!(store.begin_settle("q1").is_ok());
}

#[test]
fn different_turns_may_wait_concurrently() {
    let store = PendingQuestionStore::new();
    recorded(&store, "q1", "s1", "turn-1");
    recorded(&store, "q2", "s1", "turn-2");
    assert_eq!(store.len(), 2);
}

#[test]
fn settle_is_one_shot() {
    let store = PendingQuestionStore::new();
    recorded(&store, "q1", "s1", "turn-1");
    assert!(store.settle("q1", answered()).is_ok());
    assert!(matches!(
        store.settle("q1", answered()),
        Err(QuestionStoreError::NotFound)
    ));
    assert!(store.is_empty());
}

#[test]
fn list_filters_by_owner_session_and_directory() {
    let store = PendingQuestionStore::new();
    recorded(&store, "q1", "s1", "turn-1");
    recorded(&store, "q2", "s2", "turn-2");

    assert_eq!(store.list("owner", None, None).len(), 2);
    assert_eq!(store.list("owner", Some("s2"), None).len(), 1);
    assert_eq!(store.list("someone-else", None, None).len(), 0);
    assert_eq!(store.list("owner", None, Some("/other")).len(), 0);
}

#[test]
fn rejecting_a_session_settles_every_pending_question() {
    let store = PendingQuestionStore::new();
    store.register(pending("q1", "s1", Some("turn-1"))).unwrap();
    store.register(pending("q2", "s1", Some("turn-2"))).unwrap();
    store.register(pending("q3", "s2", Some("turn-3"))).unwrap();

    let settled = store.reject_session("s1", "session aborted");
    assert_eq!(settled.len(), 2);
    assert_eq!(store.len(), 1);
    assert!(store.pending("q1").is_none());
    assert!(store.pending("q3").is_some());
}

#[test]
fn a_settling_answer_survives_session_rejection() {
    let store = PendingQuestionStore::new();
    let mut waiting = store.register(pending("q1", "s1", Some("turn-1"))).unwrap();
    recorded(&store, "q2", "s1", "turn-2");
    store.mark_recorded("q1");

    // q1 的答复开始落库；此时会话被删除。
    assert!(store.begin_settle("q1").is_ok());
    let settled = store.reject_session("s1", "session deleted");

    // 只有仍在等待用户的 q2 被改写成拒绝；q1 的答复继续交付。
    assert_eq!(
        settled
            .iter()
            .map(|pending| pending.id.as_str())
            .collect::<Vec<_>>(),
        ["q2"]
    );
    assert_eq!(store.len(), 1);
    assert!(store.pending("q1").is_some());
    assert_eq!(
        waiting.decision.try_recv().err(),
        Some(tokio::sync::oneshot::error::TryRecvError::Empty)
    );

    // 落库完成后，答复原样到达等待方。
    store.settle("q1", answered()).unwrap();
    assert!(matches!(
        waiting.decision.blocking_recv(),
        Ok(QuestionDecision::Replied { .. })
    ));
    assert!(store.is_empty());
}

#[test]
fn a_failed_settlement_releases_the_question_for_a_retry() {
    let store = PendingQuestionStore::new();
    recorded(&store, "q1", "s1", "turn-1");

    // 写入中不允许第二个提交同时进行。
    assert!(store.begin_settle("q1").is_ok());
    assert_eq!(
        store.begin_settle("q1").err(),
        Some(QuestionStoreError::NotFound)
    );
    // 写入失败后撤销标记，提问重新可提交，也重新出现在待答复列表里。
    assert!(store.list("owner", None, None).is_empty());
    store.abort_settle("q1");
    assert_eq!(store.list("owner", None, None).len(), 1);
    assert!(store.begin_settle("q1").is_ok());
}

#[test]
fn closing_the_store_ends_every_pending_question() {
    let store = PendingQuestionStore::new();
    let mut waiting = store.register(pending("q1", "s1", Some("turn-1"))).unwrap();
    recorded(&store, "q2", "s2", "turn-2");

    let settled = store.close("plugin retired");

    // 已经发出的提问全部按取消收口，等待方拿到终态而不是一直挂着。
    assert_eq!(
        settled
            .iter()
            .map(|pending| pending.id.as_str())
            .collect::<Vec<_>>(),
        ["q1", "q2"]
    );
    assert!(store.is_empty());
    assert!(matches!(
        waiting.decision.blocking_recv(),
        Ok(QuestionDecision::Rejected { .. })
    ));

    // 入口关闭后不再接受新提问：工具即使还持有句柄也无法登记。
    assert_eq!(
        store.register(pending("q3", "s3", Some("turn-3"))).err(),
        Some(QuestionStoreError::SessionClosed)
    );
}

#[test]
fn a_settling_answer_survives_the_store_closing() {
    let store = PendingQuestionStore::new();
    let mut waiting = store.register(pending("q1", "s1", Some("turn-1"))).unwrap();
    store.mark_recorded("q1");
    assert!(store.begin_settle("q1").is_ok());

    // 答复正在落库：退役不能把它改写成“已取消”。
    assert!(store.close("plugin retired").is_empty());
    store.settle("q1", answered()).unwrap();
    assert!(matches!(
        waiting.decision.blocking_recv(),
        Ok(QuestionDecision::Replied { .. })
    ));
}
