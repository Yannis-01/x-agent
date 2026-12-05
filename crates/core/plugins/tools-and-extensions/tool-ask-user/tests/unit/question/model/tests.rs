use crate::{
    AskUserQuestionOutput, PendingQuestion, Question, QuestionAnswer, QuestionOption,
    QuestionToolResult,
};

fn question(text: &str, labels: &[&str]) -> Question {
    Question {
        question: text.to_owned(),
        header: "Header".to_owned(),
        options: labels
            .iter()
            .map(|label| QuestionOption {
                label: (*label).to_owned(),
                description: format!("{label} 的说明"),
                preview: None,
            })
            .collect(),
        multi_select: None,
        preview: None,
    }
}

#[test]
fn answers_are_keyed_by_question_text_in_order() {
    let questions = vec![
        question("选哪个？", &["A", "B"]),
        question("再选一个？", &["C"]),
    ];
    let answers = vec![
        QuestionAnswer {
            selected: vec!["B".to_owned()],
            custom: None,
        },
        QuestionAnswer::default(),
    ];
    let output = AskUserQuestionOutput::assemble(&questions, &answers);
    assert_eq!(output.answers["选哪个？"], "B");
    // 跳过题仍然出现在结果里，只是答案为空串。
    assert_eq!(output.answers["再选一个？"], "");
    assert!(output.annotations.is_empty());
}

#[test]
fn multi_select_answers_join_with_commas() {
    let answer = QuestionAnswer {
        selected: vec!["A".to_owned(), "B".to_owned()],
        custom: None,
    };
    assert_eq!(answer.joined(), "A,B");
}

#[test]
fn custom_text_is_recorded_as_annotation() {
    let questions = vec![question("用哪个？", &["A"])];
    let answers = vec![QuestionAnswer {
        selected: vec!["A".to_owned()],
        custom: Some("自定义".to_owned()),
    }];
    let output = AskUserQuestionOutput::assemble(&questions, &answers);
    assert_eq!(output.answers["用哪个？"], "A,自定义");
    assert_eq!(output.annotations["用哪个？"], "自定义");
}

#[test]
fn blank_custom_text_does_not_create_an_annotation() {
    let answer = QuestionAnswer {
        selected: vec!["A".to_owned()],
        custom: Some("   ".to_owned()),
    };
    assert!(!answer.is_skipped());
    assert_eq!(answer.joined(), "A");
}

#[test]
fn render_keeps_skipped_questions_visible() {
    let questions = vec![
        question("选哪个？", &["A", "B"]),
        question("可以跳过", &["C"]),
    ];
    let answers = vec![
        QuestionAnswer {
            selected: vec!["B".to_owned()],
            custom: Some("补充".to_owned()),
        },
        QuestionAnswer::default(),
    ];
    let rendered = AskUserQuestionOutput::assemble(&questions, &answers).render();
    assert!(rendered.contains("问：选哪个？"));
    assert!(rendered.contains("答：B,补充"));
    assert!(rendered.contains("标注：补充"));
    // 跳过的题仍然出现，只是答案为空。
    assert!(rendered.contains("问：可以跳过"));
    assert!(rendered.ends_with("答："));
}

#[test]
fn metadata_carries_answers_and_annotations() {
    let questions = vec![question("用哪个？", &["A"])];
    let answers = vec![QuestionAnswer {
        selected: vec!["A".to_owned()],
        custom: Some("自定义".to_owned()),
    }];
    let result = QuestionToolResult::assemble(&questions, &answers);
    assert_eq!(result.metadata.answers["用哪个？"], "A,自定义");
    assert_eq!(result.metadata.annotations["用哪个？"], "自定义");
    // 内容与元数据必须同源，不能一边有一边没有。
    assert_eq!(result.content.answers, result.metadata.answers);
    assert_eq!(result.content.annotations, result.metadata.annotations);
}

#[test]
fn metadata_omits_empty_collections() {
    let questions = vec![question("必答题？", &["A"])];
    let answers = vec![QuestionAnswer {
        selected: vec!["A".to_owned()],
        custom: None,
    }];
    let metadata = QuestionToolResult::assemble(&questions, &answers).metadata;
    let encoded = serde_json::to_value(&metadata).unwrap();
    assert!(encoded.get("answers").is_some());
    // 没有自由输入时不产生空的 annotations 字段。
    assert!(encoded.get("annotations").is_none());
}

#[test]
fn a_pending_question_only_matches_its_own_directory() {
    let mut pending = PendingQuestion {
        id: "q1".to_owned(),
        session_id: "s1".to_owned(),
        directory: "/work".to_owned(),
        owner_id: "owner".to_owned(),
        questions: Vec::new(),
        tool: None,
        agent: None,
        turn_id: None,
    };
    // 不带目录时匹配全部；带目录时只有同目录的提问可以收口。
    assert!(pending.in_directory(None));
    assert!(pending.in_directory(Some("/work")));
    assert!(!pending.in_directory(Some("/other")));
    pending.directory = "/other".to_owned();
    assert!(pending.in_directory(Some("/other")));
}
