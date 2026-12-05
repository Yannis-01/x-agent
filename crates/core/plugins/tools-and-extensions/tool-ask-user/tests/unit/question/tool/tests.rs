use crate::{
    ASK_USER_QUESTION_TOOL_NAME, AskRequest, AskUserQuestionOutcome, AskUserQuestionTool,
    NoopQuestionPublisher, PendingQuestion, PendingQuestionStore, QuestionAnswer, QuestionDecision,
    QuestionOrigin, QuestionPublisher, QuestionResultMetadata, QuestionStoreError,
    QuestionToolError,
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
        Arc::new(NoopQuestionPublisher),
        origin(),
    ))
}

/// 记录器：可以被告知下一次写入如何失败，用来模拟会话存储暂时不可写，
/// 或者提问已在存储层被结束（例如所属会话被删除）。
struct FailingPublisher {
    /// `Some(error)` 时下一次答复写入返回该错误；`None` 表示写入成功。
    reply_failure: Mutex<Option<QuestionStoreError>>,
}

impl FailingPublisher {
    fn failing(error: QuestionStoreError) -> Self {
        Self {
            reply_failure: Mutex::new(Some(error)),
        }
    }
}

impl QuestionPublisher for FailingPublisher {
    fn asked(&self, _pending: &PendingQuestion) -> Result<(), QuestionStoreError> {
        Ok(())
    }
    fn replied(
        &self,
        _pending: &PendingQuestion,
        _answers: &[Vec<String>],
        _metadata: &QuestionResultMetadata,
    ) -> Result<(), QuestionStoreError> {
        match self.reply_failure.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    fn rejected(
        &self,
        _pending: &PendingQuestion,
        _reason: Option<&str>,
    ) -> Result<(), QuestionStoreError> {
        Ok(())
    }
}

const VALID: &str = r#"{"questions":[{"question":"选哪个？","header":"选择","options":[{"label":"A","description":"选 A"},{"label":"B","description":"选 B"}]}]}"#;

/// 用给定的记录器发起一次有效提问，返回工具、提问 ID 和等待方的接收端。
fn ask_with(
    publisher: Arc<dyn QuestionPublisher>,
) -> (
    AskUserQuestionTool,
    String,
    tokio::sync::oneshot::Receiver<QuestionDecision>,
) {
    let tool = AskUserQuestionTool::new(PendingQuestionStore::new(), publisher, origin());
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

#[test]
fn a_failed_persistence_keeps_the_question_pending_for_a_retry() {
    let publisher = Arc::new(FailingPublisher::failing(QuestionStoreError::Persistence));
    let (tool, request_id, _) = ask_with(publisher.clone());

    // 存储暂时不可写：提交不被确认，错误如实返回，提问仍然挂着。
    assert!(matches!(
        tool.reply(&request_id, answer()),
        Err(QuestionToolError::Store(QuestionStoreError::Persistence))
    ));
    assert_eq!(tool.store().len(), 1, "the question must stay pending");

    // 存储恢复后重试同一份答案：这次落库成功，提问才被收口。
    *publisher.reply_failure.lock().unwrap() = None;
    let result = tool.reply(&request_id, answer()).unwrap();
    assert_eq!(result.content.answers["选哪个？"], "B");
    assert!(tool.store().is_empty());
}

#[test]
fn a_question_already_ended_in_storage_is_closed_instead_of_retried() {
    // 场景：答复开始提交后，所属会话被删除。删除事务已在存储层结束了这条提问，
    // 因此随后的写入报告“已结束”，而不是存储故障。
    let publisher = Arc::new(FailingPublisher::failing(QuestionStoreError::NotFound));
    let (tool, request_id, decision) = ask_with(publisher);

    assert!(matches!(
        tool.reply(&request_id, answer()),
        Err(QuestionToolError::Store(QuestionStoreError::NotFound))
    ));
    // 这条提问不会再等到答复：它已从挂起表移除，客户端看不到它，也无法再提交。
    assert!(tool.store().is_empty());
    assert!(matches!(
        tool.reply(&request_id, answer()),
        Err(QuestionToolError::Store(QuestionStoreError::NotFound))
    ));
    // 等待方被唤醒并得知提问已取消，而不是永远挂着。
    assert!(matches!(
        decision.blocking_recv(),
        Ok(QuestionDecision::Rejected { .. })
    ));
}

#[test]
fn a_failed_question_record_does_not_leave_the_tool_waiting() {
    struct Refusing;
    impl QuestionPublisher for Refusing {
        fn asked(&self, _pending: &PendingQuestion) -> Result<(), QuestionStoreError> {
            Err(QuestionStoreError::Persistence)
        }
        fn replied(
            &self,
            _pending: &PendingQuestion,
            _answers: &[Vec<String>],
            _metadata: &QuestionResultMetadata,
        ) -> Result<(), QuestionStoreError> {
            Ok(())
        }
        fn rejected(
            &self,
            _pending: &PendingQuestion,
            _reason: Option<&str>,
        ) -> Result<(), QuestionStoreError> {
            Ok(())
        }
    }
    let tool = AskUserQuestionTool::new(PendingQuestionStore::new(), Arc::new(Refusing), origin());

    // 提问事实写不进去：这次提问不进入等待，也不占用本轮的交互名额。
    assert!(matches!(
        tool.ask(VALID, request("turn-1")),
        Err(QuestionToolError::Store(QuestionStoreError::Persistence))
    ));
    assert!(tool.store().is_empty());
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
    assert_eq!(
        definition.description,
        "Ask the user a concise question when you need confirmation, a choice, or missing information before proceeding."
    );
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
