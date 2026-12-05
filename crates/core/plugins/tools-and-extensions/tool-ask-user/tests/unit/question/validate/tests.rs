use crate::{
    AskUserQuestionInput, PreviewViolation, Question, QuestionOption, QuestionValidationError,
    validate,
};

fn option(label: &str) -> QuestionOption {
    QuestionOption {
        label: label.to_owned(),
        description: format!("{label} 的说明"),
        preview: None,
    }
}

fn question(text: &str, labels: &[&str]) -> Question {
    Question {
        question: text.to_owned(),
        header: format!("{text} 的标题"),
        options: labels.iter().map(|label| option(label)).collect(),
        multi_select: None,
        preview: None,
    }
}

fn input(questions: Vec<Question>) -> AskUserQuestionInput {
    AskUserQuestionInput { questions }
}

#[test]
fn accepts_a_well_formed_form() {
    let form = input(vec![question("选哪个？", &["A", "B"])]);
    assert!(validate(&form).is_ok());
}

#[test]
fn rejects_empty_and_oversized_forms() {
    assert!(matches!(
        validate(&input(Vec::new())),
        Err(QuestionValidationError::QuestionCount { actual: 0 })
    ));
    let eleven = (0..11)
        .map(|index| question(&format!("问题 {index}"), &["A"]))
        .collect();
    assert!(matches!(
        validate(&input(eleven)),
        Err(QuestionValidationError::QuestionCount { actual: 11 })
    ));
}

#[test]
fn rejects_a_question_without_options() {
    let form = input(vec![question("没有选项？", &[])]);
    assert!(matches!(
        validate(&form),
        Err(QuestionValidationError::NoOptions { .. })
    ));
}

#[test]
fn question_text_must_be_unique_across_questions() {
    let form = input(vec![
        question("重复的问题", &["A"]),
        question("重复的问题", &["B"]),
    ]);
    assert!(matches!(
        validate(&form),
        Err(QuestionValidationError::DuplicateQuestion { .. })
    ));
}

#[test]
fn identical_labels_in_different_questions_are_allowed() {
    let form = input(vec![
        question("第一个问题", &["是", "否"]),
        question("第二个问题", &["是", "否"]),
    ]);
    assert!(validate(&form).is_ok());
}

#[test]
fn labels_must_be_unique_within_a_question() {
    let form = input(vec![question("重复 label", &["A", "A"])]);
    assert!(matches!(
        validate(&form),
        Err(QuestionValidationError::DuplicateOptionLabel { .. })
    ));
}

#[test]
fn preview_rejects_full_documents_scripts_and_bare_text() {
    let mut full_document = question("文档", &["A"]);
    full_document.preview = Some("<!DOCTYPE html><div>hi</div>".to_owned());
    assert!(matches!(
        validate(&input(vec![full_document])),
        Err(QuestionValidationError::Preview {
            reason: PreviewViolation::FullDocument,
            ..
        })
    ));

    let mut script = question("脚本", &["A"]);
    script.options[0].preview = Some("<script>alert(1)</script>".to_owned());
    assert!(matches!(
        validate(&input(vec![script])),
        Err(QuestionValidationError::Preview {
            reason: PreviewViolation::ScriptOrStyle,
            ..
        })
    ));

    let mut bare = question("纯文本", &["A"]);
    bare.options[0].preview = Some("没有标签".to_owned());
    assert!(matches!(
        validate(&input(vec![bare])),
        Err(QuestionValidationError::Preview {
            reason: PreviewViolation::NoTags,
            ..
        })
    ));
}

#[test]
fn preview_accepts_a_fragment() {
    let mut fragment = question("片段", &["A"]);
    fragment.options[0].preview = Some("<div class=\"x\">hi</div>".to_owned());
    assert!(validate(&input(vec![fragment])).is_ok());
}

#[test]
fn preview_checks_are_case_insensitive() {
    let mut upper = question("大写", &["A"]);
    upper.options[0].preview = Some("<SCRIPT>x</SCRIPT>".to_owned());
    assert!(matches!(
        validate(&input(vec![upper])),
        Err(QuestionValidationError::Preview { .. })
    ));
}

#[test]
fn preview_with_multibyte_text_is_handled_without_panicking() {
    // 预览来自模型参数，属于外部输入：多字节字符夹在标签之间时，校验必须正常判定。
    let mut mixed = question("多字节", &["A"]);
    mixed.options[0].preview = Some("中文说明 <b>重点</b> 结束".to_owned());
    assert!(validate(&input(vec![mixed])).is_ok());

    // 只有比较符号、没有标签名的多字节内容：判定为“没有标签”，不 panic。
    let mut no_tag = question("无标签", &["A"]);
    no_tag.options[0].preview = Some("1 < 2，3 > 2".to_owned());
    assert!(matches!(
        validate(&input(vec![no_tag])),
        Err(QuestionValidationError::Preview {
            reason: PreviewViolation::NoTags,
            ..
        })
    ));
}

#[test]
fn an_unterminated_tag_is_not_treated_as_html() {
    // 只有标签名、没有闭合的 `>`：这是残缺片段而不是 HTML，不能借它通过预览校验。
    let mut unterminated = question("残缺标签", &["A"]);
    unterminated.options[0].preview = Some("说明 <div".to_owned());
    assert!(matches!(
        validate(&input(vec![unterminated])),
        Err(QuestionValidationError::Preview {
            reason: PreviewViolation::NoTags,
            ..
        })
    ));

    // 带属性的完整标签仍然有效：标签名之后是空白，属性之后才闭合。
    let mut attributed = question("带属性", &["A"]);
    attributed.options[0].preview = Some("<div class=\"x\">hi</div>".to_owned());
    assert!(validate(&input(vec![attributed])).is_ok());
}
