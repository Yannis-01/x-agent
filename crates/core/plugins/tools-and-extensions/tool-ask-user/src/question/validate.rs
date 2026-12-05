//! `AskUserQuestion` 的输入校验。
//!
//! 校验发生在权限确认之前：不合法的表单不会产生任何 `permission.asked` 或
//! `question.asked`，只把错误文案回给模型，由模型自行修正后重试。文案与设计文档
//! 逐字一致，因为模型是按这些措辞纠正输入的。

use super::model::{AskUserQuestionInput, MAX_QUESTIONS, MIN_QUESTIONS};
use thiserror::Error;

/// 校验失败原因。
///
/// 变体携带定位信息供测试与诊断使用，但不进入模型可见文案：设计规定的拒绝理由
/// 是固定的一句话，模型据此就知道该改哪一类错误。
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum QuestionValidationError {
    /// 题量不在 1..=10。
    #[error("questions 数量须在 1-10 之间")]
    QuestionCount {
        /// 实际提交的题量。
        actual: usize,
    },
    /// 某题没有任何候选项。
    #[error("每题至少需要 1 个选项")]
    NoOptions {
        /// 出问题的题面短标题。
        header: String,
    },
    /// 题面文本在调用内重复。
    #[error("问题文本须跨题唯一")]
    DuplicateQuestion {
        /// 重复出现的题面。
        question: String,
    },
    /// 同题内候选项 label 重复。
    #[error("选项 label 须题内唯一")]
    DuplicateOptionLabel {
        /// 出问题的题面。
        question: String,
        /// 重复出现的 label。
        label: String,
    },
    /// 预览片段不满足 HTML 约束。
    #[error("{}", preview_message(*reason))]
    Preview {
        /// 出问题的题面短标题。
        header: String,
        /// 具体违规形态。
        reason: PreviewViolation,
    },
}

/// 预览片段的三种违规形态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewViolation {
    /// 提交了完整文档（`<html>`、`<body>`、`<!DOCTYPE>`）。
    FullDocument,
    /// 包含脚本或样式。
    ScriptOrStyle,
    /// 一个标签都没有。
    NoTags,
}

/// 预览违规对应的设计文案。
const fn preview_message(violation: PreviewViolation) -> &'static str {
    match violation {
        PreviewViolation::FullDocument => "不得提交完整文档",
        PreviewViolation::ScriptOrStyle => "不得包含脚本或样式",
        PreviewViolation::NoTags => "须至少包含一个 HTML 标签",
    }
}

/// 按设计规定的顺序校验整份表单。
///
/// 顺序固定为：题量、每题选项数、题面唯一、选项 label 唯一、预览格式。先报出的
/// 错误更接近模型最容易犯的错，避免一次修正后又暴露出下一层问题。
pub fn validate(input: &AskUserQuestionInput) -> Result<(), QuestionValidationError> {
    let count = input.questions.len();
    if !(MIN_QUESTIONS..=MAX_QUESTIONS).contains(&count) {
        return Err(QuestionValidationError::QuestionCount { actual: count });
    }

    for question in &input.questions {
        if question.options.is_empty() {
            return Err(QuestionValidationError::NoOptions {
                header: question.header.clone(),
            });
        }
    }

    let mut seen_questions = std::collections::BTreeSet::new();
    for question in &input.questions {
        if !seen_questions.insert(question.question.as_str()) {
            return Err(QuestionValidationError::DuplicateQuestion {
                question: question.question.clone(),
            });
        }
    }

    for question in &input.questions {
        let mut labels = std::collections::BTreeSet::new();
        for option in &question.options {
            if !labels.insert(option.label.as_str()) {
                return Err(QuestionValidationError::DuplicateOptionLabel {
                    question: question.question.clone(),
                    label: option.label.clone(),
                });
            }
        }
    }

    for question in &input.questions {
        if let Some(preview) = question.preview.as_deref()
            && let Some(reason) = preview_violation(preview)
        {
            return Err(QuestionValidationError::Preview {
                header: question.header.clone(),
                reason,
            });
        }
        for option in &question.options {
            if let Some(preview) = option.preview.as_deref()
                && let Some(reason) = preview_violation(preview)
            {
                return Err(QuestionValidationError::Preview {
                    header: question.header.clone(),
                    reason,
                });
            }
        }
    }

    Ok(())
}

/// 预览片段的判定。标签识别不区分大小写，避免用大小写变体绕过黑名单。
fn preview_violation(preview: &str) -> Option<PreviewViolation> {
    let lowered = preview.to_ascii_lowercase();
    if lowered.contains("<html") || lowered.contains("<body") || lowered.contains("<!doctype") {
        return Some(PreviewViolation::FullDocument);
    }
    if lowered.contains("<script") || lowered.contains("<style") {
        return Some(PreviewViolation::ScriptOrStyle);
    }
    if !has_html_tag(&lowered) {
        return Some(PreviewViolation::NoTags);
    }
    None
}

/// 是否至少包含一个形如 `<tag>`、`<tag ...>` 或 `</tag>` 的片段。
///
/// 预览内容来自模型参数，属于外部输入，可能含任意多字节字符；切片一律走边界检查，
/// 越界时结束查找而不是 panic。
fn has_html_tag(lowered: &str) -> bool {
    let bytes = lowered.as_bytes();
    let mut index = 0;
    while let Some(offset) = lowered.get(index..).and_then(|rest| rest.find('<')) {
        let Some(start) = index.checked_add(offset).and_then(|at| at.checked_add(1)) else {
            return false;
        };
        let mut cursor = start;
        if bytes.get(cursor) == Some(&b'/') {
            cursor += 1;
        }
        let name_start = cursor;
        while let Some(byte) = bytes.get(cursor) {
            if byte.is_ascii_alphanumeric() {
                cursor += 1;
            } else {
                break;
            }
        }
        // 只有完整的标签才算：标签名之后必须读到闭合的 `>`，属性可以夹在中间，
        // 但 `<div`、`<div ` 这样的残缺片段不是 HTML，不能借它通过预览校验。
        if cursor > name_start {
            let mut scan = cursor;
            while let Some(byte) = bytes.get(scan) {
                match byte {
                    b'>' => return true,
                    // 属性里不会再出现 `<`：遇到它就是遇到了下一个标签的起点。
                    b'<' => break,
                    _ => scan += 1,
                }
            }
        }
        // `<` 是单字节字符，其后必然是字符边界；仍用边界检查兜底，不依赖这个前提。
        if !lowered.is_char_boundary(start) {
            return false;
        }
        index = start;
    }
    false
}

#[cfg(test)]
#[path = "../../tests/unit/question/validate/tests.rs"]
mod tests;
