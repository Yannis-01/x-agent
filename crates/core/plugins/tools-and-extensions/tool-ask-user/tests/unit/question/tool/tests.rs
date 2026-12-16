use crate::{
    ASK_USER_QUESTION_TOOL_NAME, AskRequest, AskUserQuestionOutcome, AskUserQuestionTool,
    NoopQuestionEvents, PendingQuestionStore, QuestionAnswer, QuestionDecision, QuestionOrigin,
    QuestionStoreError, QuestionToolError, SessionDirectoryResolver,
};
use std::sync::{Arc, Mutex};

fn request(turn: &str) -> AskRequest {
    AskRequest {
        session_id: "session-1".to_owned(),
        directory: "/work".to_owned(),
        owner_id: "owner".to_owned(),
        turn_id: Some(turn.to_owned()),
        tool: None,
        agent: None,
    }
}

fn origin() -> QuestionOrigin {
    QuestionOrigin {
        directory: "/work".to_owned(),
        owner_id: "owner".to_owned(),
    }
}

fn tool() -> Arc<AskUserQuestionTool> {
    Arc::new(AskUserQuestionTool::new(
        PendingQuestionStore::new(),
        Arc::new(NoopQuestionEvents),
        origin(),
    ))
}

/// 记录已发出的事件，用来核对提问、答复与拒绝各发了一次通知。
#[derive(Default)]
struct RecordingEvents {
    asked: Mutex<Vec<String>>,
    replied: Mutex<Vec<String>>,
    rejected: Mutex<Vec<String>>,
}

impl crate::QuestionEvents for RecordingEvents {
    fn asked(&self, event: crate::QuestionAskedProperties) {
        self.asked.lock().unwrap().push(event.id);
    }
    fn replied(&self, event: crate::QuestionRepliedProperties) {
        self.replied.lock().unwrap().push(event.request_id);
    }
    fn rejected(&self, event: crate::QuestionRejectedProperties) {
        self.rejected.lock().unwrap().push(event.request_id);
    }
}

const VALID: &str = r#"{"questions":[{"question":"选哪个？","header":"选择","options":[{"label":"A","description":"选 A"},{"label":"B","description":"选 B"}]}]}"#;

/// 用给定的事件出口发起一次有效提问，返回工具、提问 ID 和等待方的接收端。
fn ask_with(
    events: Arc<dyn crate::QuestionEvents>,
) -> (
    AskUserQuestionTool,
    String,
    tokio::sync::oneshot::Receiver<QuestionDecision>,
) {
    let tool = AskUserQuestionTool::new(PendingQuestionStore::new(), events, origin());
    let AskUserQuestionOutcome::Waiting {
        request_id,
        decision,
    } = tool.ask(VALID, request("turn-1")).unwrap()
    else {
        panic!("a valid form must wait for the user");
    };
    (tool, request_id, decision)
}

/// 对 VALID 那道题的一份合法答案。
fn answer() -> Vec<QuestionAnswer> {
    vec![QuestionAnswer {
        selected: vec!["B".to_owned()],
        custom: None,
    }]
}

/// 提问、答复与拒绝各发出一次通知，负载沿用契约的字段名。
#[test]
fn asking_replying_and_rejecting_each_publish_one_event() {
    let events = Arc::new(RecordingEvents::default());
    let (tool, request_id, decision) = ask_with(events.clone());
    assert_eq!(*events.asked.lock().unwrap(), vec![request_id.clone()]);

    let result = tool.reply(&request_id, answer()).unwrap();
    assert_eq!(result.content.answers["选哪个？"], "B");
    assert!(tool.store().is_empty());
    assert!(matches!(
        decision.blocking_recv(),
        Ok(QuestionDecision::Replied { .. })
    ));
    assert_eq!(*events.replied.lock().unwrap(), vec![request_id]);
    assert!(events.rejected.lock().unwrap().is_empty());
}

#[test]
/// 拒绝发出一次 `question.rejected`，等待方被唤醒并得知提问已取消。
#[test]
fn rejecting_publishes_one_event_and_wakes_the_waiter() {
    let events = Arc::new(RecordingEvents::default());
    let (tool, request_id, decision) = ask_with(events.clone());
    tool.reject(&request_id, None).unwrap();
    assert!(tool.store().is_empty());
    assert_eq!(*events.rejected.lock().unwrap(), vec![request_id.clone()]);
    assert!(events.replied.lock().unwrap().is_empty());
    assert!(matches!(
        decision.blocking_recv(),
        Ok(QuestionDecision::Rejected { .. })
    ));
    // 已收口的提问不能再提交：重复拒绝报告“已结束”。
    assert!(matches!(
        tool.reject(&request_id, None),
        Err(QuestionToolError::Store(QuestionStoreError::NotFound))
    ));
}

#[test]
fn tool_name_matches_the_design() {
    assert_eq!(ASK_USER_QUESTION_TOOL_NAME, "AskUserQuestion");
}

#[test]
fn valid_form_registers_a_pending_question() {
    let tool = tool();
    let outcome = tool.ask(VALID, request("turn-1")).unwrap();
    let AskUserQuestionOutcome::Waiting { request_id, .. } = outcome else {
        panic!("expected the tool to wait for an answer");
    };
    assert!(request_id.starts_with("question-turn-"));
    assert_eq!(tool.store().len(), 1);
}

#[test]
fn invalid_form_reports_the_design_message_and_registers_nothing() {
    let tool = tool();
    let empty = r#"{"questions":[]}"#;
    match tool.ask(empty, request("turn-1")) {
        Err(QuestionToolError::Invalid(error)) => {
            assert!(error.to_string().contains("1-10"));
        }
        _ => panic!("expected a validation error"),
    }
    assert!(tool.store().is_empty());
}

fn tool_with_session_directories(
    directories: Option<SessionDirectoryResolver>,
) -> AskUserQuestionTool {
    AskUserQuestionTool::with_session_directories(
        PendingQuestionStore::new(),
        Arc::new(NoopQuestionEvents),
        origin(),
        directories,
    )
}

#[test]
fn the_session_directory_wins_over_the_assembled_origin() {
    let resolver: SessionDirectoryResolver =
        Arc::new(|session| (session == "session-1").then(|| "C:\\Users\\me\\project".to_owned()));
    let tool = tool_with_session_directories(Some(resolver));
    let outcome = tool.ask(VALID, request("turn-1")).unwrap();
    let AskUserQuestionOutcome::Waiting { request_id, .. } = outcome else {
        panic!("expected the tool to wait for an answer");
    };
    let pending = tool.store().pending(&request_id).unwrap();
    assert_eq!(pending.directory, "C:\\Users\\me\\project");
}

#[test]
fn an_unresolvable_session_falls_back_to_the_assembled_origin() {
    // 会话已结束或目录不可读：解析器返回 `None`，提问仍然记到装配目录下。
    let resolver: SessionDirectoryResolver = Arc::new(|_session| None);
    let tool = tool_with_session_directories(Some(resolver));
    let outcome = tool.ask(VALID, request("turn-3")).unwrap();
    let AskUserQuestionOutcome::Waiting { request_id, .. } = outcome else {
        panic!("expected the tool to wait for an answer");
    };
    let pending = tool.store().pending(&request_id).unwrap();
    assert_eq!(pending.directory, "/work");
}

#[test]
fn without_a_resolver_the_assembled_origin_is_used() {
    let tool = tool_with_session_directories(None);
    let outcome = tool.ask(VALID, request("turn-4")).unwrap();
    let AskUserQuestionOutcome::Waiting { request_id, .. } = outcome else {
        panic!("expected the tool to wait for an answer");
    };
    let pending = tool.store().pending(&request_id).unwrap();
    assert_eq!(pending.directory, "/work");
}

#[test]
fn malformed_arguments_are_rejected() {
    let tool = tool();
    assert!(matches!(
        tool.ask("not json", request("turn-1")),
        Err(QuestionToolError::Malformed(_))
    ));
}

#[test]
fn second_call_in_the_same_turn_is_refused() {
    let tool = tool();
    tool.ask(VALID, request("turn-1")).unwrap();
    match tool.ask(VALID, request("turn-1")) {
        Err(QuestionToolError::Store(QuestionStoreError::TurnInteractionExists { .. })) => {}
        _ => panic!("expected the singleton guard to fire"),
    }
}

#[test]
fn reply_requires_one_answer_per_question() {
    let tool = tool();
    let AskUserQuestionOutcome::Waiting { request_id, .. } =
        tool.ask(VALID, request("turn-1")).unwrap()
    else {
        panic!("expected the tool to wait");
    };
    assert!(matches!(
        tool.reply(&request_id, Vec::new()),
        Err(QuestionToolError::AnswerCount {
            expected: 1,
            actual: 0
        })
    ));
    // 校验失败不能消费掉挂起记录。
    assert_eq!(tool.store().len(), 1);
}

#[test]
fn reply_projects_the_answer_and_finishes_the_request() {
    let tool = tool();
    let AskUserQuestionOutcome::Waiting { request_id, .. } =
        tool.ask(VALID, request("turn-1")).unwrap()
    else {
        panic!("expected the tool to wait");
    };
    let output = tool
        .reply(
            &request_id,
            vec![QuestionAnswer {
                selected: vec!["B".to_owned()],
                custom: None,
            }],
        )
        .unwrap();
    assert_eq!(output.content.answers["选哪个？"], "B");
    // 元数据随结果一起返回，且与内容同源。
    assert_eq!(output.metadata.answers["选哪个？"], "B");
    assert!(tool.store().is_empty());
    assert!(matches!(
        tool.reply(&request_id, vec![QuestionAnswer::default()]),
        Err(QuestionToolError::Store(QuestionStoreError::NotFound))
    ));
}

#[test]
fn reject_finishes_the_request_without_answers() {
    let tool = tool();
    let AskUserQuestionOutcome::Waiting { request_id, .. } =
        tool.ask(VALID, request("turn-1")).unwrap()
    else {
        panic!("expected the tool to wait");
    };
    tool.reject(&request_id, None).unwrap();
    assert!(tool.store().is_empty());
    assert!(matches!(
        tool.reject(&request_id, None),
        Err(QuestionToolError::Store(QuestionStoreError::NotFound))
    ));
}

#[test]
fn schema_forbids_unknown_fields_and_bounds_the_question_count() {
    let schema = AskUserQuestionTool::input_schema();
    assert_eq!(schema["additionalProperties"], false);
    let questions = &schema["properties"]["questions"];
    assert_eq!(questions["minItems"], 1);
    assert_eq!(questions["maxItems"], 10);
    assert_eq!(questions["items"]["additionalProperties"], false);
}

#[test]
fn definition_matches_the_design_wording() {
    let tool = tool();
    let definition = tool.definition().unwrap();
    assert_eq!(definition.name.as_str(), "AskUserQuestion");
    assert_eq!(definition.description, crate::ASK_USER_QUESTION_DESCRIPTION);
    assert_eq!(
        crate::ASK_USER_QUESTION_SEARCH_HINT,
        "prompt the user with a multiple-choice question"
    );
    // 参数 schema 是封闭对象：模型多写字段会被运行时直接拒绝。
    assert_eq!(definition.input_schema["additionalProperties"], false);
    assert_eq!(
        definition.input_schema["properties"]["questions"]["maxItems"],
        10
    );
    // 只读是权限规则的输入：计划模式据此放行，其余模式照常询问用户。
    assert!(definition.effect() == tool_execution_contracts::ToolEffect::ReadOnly);
}

#[test]
fn wire_answers_split_labels_from_custom_text() {
    let questions = vec![crate::Question {
        question: "选哪个？".to_owned(),
        header: "选择".to_owned(),
        options: vec![
            crate::QuestionOption {
                label: "A".to_owned(),
                description: "选 A".to_owned(),
                preview: None,
            },
            crate::QuestionOption {
                label: "B".to_owned(),
                description: "选 B".to_owned(),
                preview: None,
            },
        ],
        multi_select: Some(true),
        preview: None,
    }];
    let projected =
        crate::project_wire_answers(&questions, &[vec!["B".to_owned(), "自己写".to_owned()]])
            .unwrap();
    assert_eq!(projected[0].selected, vec!["B".to_owned()]);
    assert_eq!(projected[0].custom.as_deref(), Some("自己写"));
}

#[test]
fn wire_answers_keep_skipped_questions_in_place() {
    let questions = vec![crate::Question {
        question: "可以跳过".to_owned(),
        header: "跳过".to_owned(),
        options: vec![crate::QuestionOption {
            label: "A".to_owned(),
            description: "选 A".to_owned(),
            preview: None,
        }],
        multi_select: None,
        preview: None,
    }];
    let projected = crate::project_wire_answers(&questions, &[Vec::new()]).unwrap();
    assert_eq!(projected.len(), 1);
    assert!(projected[0].is_skipped());
}

#[test]
fn wire_answers_must_match_the_question_count() {
    let questions = vec![crate::Question {
        question: "只有一题".to_owned(),
        header: "一题".to_owned(),
        options: vec![crate::QuestionOption {
            label: "A".to_owned(),
            description: "选 A".to_owned(),
            preview: None,
        }],
        multi_select: None,
        preview: None,
    }];

    // 多传一组：不能截断后当成合法请求。
    assert!(matches!(
        crate::project_wire_answers(&questions, &[Vec::new(), Vec::new()]),
        Err(crate::QuestionToolError::AnswerCount {
            expected: 1,
            actual: 2
        })
    ));
    // 少传一组：同样拒绝，而不是用空答案补齐。
    assert!(matches!(
        crate::project_wire_answers(&questions, &[]),
        Err(crate::QuestionToolError::AnswerCount {
            expected: 1,
            actual: 0
        })
    ));
}
