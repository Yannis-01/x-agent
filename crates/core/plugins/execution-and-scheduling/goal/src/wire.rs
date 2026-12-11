//! goal 的对外格式与检查点策略的推断。
//!
//! 内部目标对象与对外的 `ThreadGoalValue` 字段相同、类型不同：对外的数值是 `f64`，状态、
//! 检查点策略的来源和评估结果是枚举。[`to_wire`] 负责两者之间的转换。
//!
//! [`checkpoint_policy_from_objective`] 从目标文本推断是否采用“在阶段边界暂停”的策略
//! （设计 7.6.1 节）。它是纯函数，不调用模型。

use context_management_contracts::transcript::transcript::{
    GoalCheckpointPolicy, GoalLatestEvaluation,
};
use core_wire::responses::session::{
    GoalCheckpointPolicy as WireCheckpointPolicy, GoalCheckpointPolicySource,
    GoalLatestEvaluation as WireLatestEvaluation, GoalLatestEvaluationResult, ThreadGoalValue,
    ThreadGoalValueStatus,
};

use crate::goal::state::{Goal, GoalStatus};

/// 检查点策略的来源在对外格式里的取值。本实现只从目标文本推断策略（设计 D-39），存储的来源
/// 因此只有这一个值。
const POLICY_SOURCE_OBJECTIVE: &str = "objective";

/// 把内部的目标对象转成对外的格式。
///
/// 对外格式包含 `revision`：写入侧每次写目标都递增它，读侧用它做并发控制。
/// 对外格式里的 `continuation_prompt` 本实现不使用，留空（设计 5.8 节 Q-14）。
pub fn to_wire(goal: &Goal) -> ThreadGoalValue {
    ThreadGoalValue {
        thread_id: goal.thread_id.clone(),
        goal_id: goal.goal_id.clone(),
        objective: goal.objective.clone(),
        status: status_to_wire(goal.status),
        token_budget: goal.token_budget.map(|budget| budget as f64),
        checkpoint_policy: goal.checkpoint_policy.as_ref().map(policy_to_wire),
        tokens_used: goal.tokens_used as f64,
        time_used_seconds: goal.time_used_seconds as f64,
        turns_evaluated: f64::from(goal.turns_evaluated),
        consecutive_completion_rejections: goal.consecutive_completion_rejections.map(f64::from),
        consecutive_evaluation_failures: goal.consecutive_evaluation_failures.map(f64::from),
        latest_evaluation: goal.latest_evaluation.as_ref().and_then(evaluation_to_wire),
        created_at: goal.created_at as f64,
        updated_at: goal.updated_at as f64,
        continuation_prompt: None,
        revision: goal.revision as f64,
    }
}

fn status_to_wire(status: GoalStatus) -> ThreadGoalValueStatus {
    match status {
        GoalStatus::Active => ThreadGoalValueStatus::Active,
        GoalStatus::Paused => ThreadGoalValueStatus::Paused,
        GoalStatus::BudgetLimited => ThreadGoalValueStatus::BudgetLimited,
        GoalStatus::Complete => ThreadGoalValueStatus::Complete,
    }
}

fn policy_to_wire(policy: &GoalCheckpointPolicy) -> WireCheckpointPolicy {
    // 对外的来源是只有一个取值的枚举，本实现写入的来源也只有这一个值，两者一一对应。
    WireCheckpointPolicy {
        stage_boundary_pause: policy.stage_boundary_pause,
        source: GoalCheckpointPolicySource::Objective,
    }
}

/// 把最近一次评估转成对外格式。
///
/// 对外的评估结果只有四个取值。存储的结果不是其中之一时返回 `None`：对外格式无法表达它，
/// 换成任何一个取值都会对外报告一个没有得出过的结论。
fn evaluation_to_wire(evaluation: &GoalLatestEvaluation) -> Option<WireLatestEvaluation> {
    let result = match evaluation.result.as_str() {
        "satisfied" => GoalLatestEvaluationResult::Satisfied,
        "needs_revision" => GoalLatestEvaluationResult::NeedsRevision,
        "blocked" => GoalLatestEvaluationResult::Blocked,
        "failed" => GoalLatestEvaluationResult::Failed,
        _ => return None,
    };
    Some(WireLatestEvaluation {
        result,
        reason: evaluation.reason.clone(),
        evaluated_at: evaluation.evaluated_at as f64,
    })
}

/// “阶段”类关键词：目标文本用它们表示工作分成几段进行。
const STAGE_WORDS: &[&str] = &[
    "阶段",
    "批次",
    "模块",
    "里程碑",
    "stage",
    "phase",
    "milestone",
    "checkpoint",
];

/// “暂停或检查”类关键词：目标文本用它们表示希望在段与段之间停下来看一看。
const PAUSE_WORDS: &[&str] = &[
    "暂停",
    "停下来",
    "检查",
    "确认",
    "pause",
    "stop",
    "check",
    "confirm",
];

/// 否定词：出现在“暂停或检查”类关键词之前不远处时，那个关键词不算数。
const NEGATION_WORDS: &[&str] = &["不用", "不需要", "无需", "不必", "no need to", "don't"];

/// 中文关键词之前的否定词窗口（字符数）。
const NEGATION_WINDOW: usize = 8;

/// 英文关键词之前的否定词窗口（字符数）。
const NEGATION_WINDOW_ENGLISH: usize = 12;

/// 弯撇号（U+2019）。输入法常常用它代替直撇号。
const CURLY_APOSTROPHE: char = '\u{2019}';

/// 从目标文本推断检查点策略。
///
/// 目标文本**同时**出现“阶段”类和“暂停或检查”类的关键词，并且“暂停或检查”类的关键词里至少
/// 有一个没有被否定时，返回“在阶段边界暂停”的策略；其余情况返回 `None`。中英文都识别，英文
/// 不区分大小写。关键词表见设计 7.6.1 节。
pub fn checkpoint_policy_from_objective(objective: &str) -> Option<GoalCheckpointPolicy> {
    // 统一转成小写再匹配，因此英文关键词与否定词都不区分大小写；中文不受影响。位置都在处理后的
    // 文本里计算。
    let text = normalise(objective);
    if !STAGE_WORDS.iter().any(|word| text.contains(word)) {
        return None;
    }
    let has_pause_word = PAUSE_WORDS.iter().any(|word| {
        text.match_indices(word)
            .any(|(start, found)| !is_negated(&text, start, found))
    });
    if !has_pause_word {
        return None;
    }
    Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: POLICY_SOURCE_OBJECTIVE.to_owned(),
    })
}

/// 把目标文本整理成便于匹配的形态：转成小写，并把弯撇号换成直撇号。
///
/// 弯撇号与直撇号是一字两形，“don’t”与“don't”的意思相同。替换是一个字符换一个字符，字符
/// 个数不变，所以按字符计的否定词窗口不受影响。两种撇号的 UTF-8 长度不同，位置因此都在替换
/// 之后的文本里计算。
fn normalise(objective: &str) -> String {
    objective.to_lowercase().replace(CURLY_APOSTROPHE, "'")
}

/// 从 `start` 开始的“暂停或检查”类关键词 `word` 是否被否定。
///
/// 关键词之前 8 个字符之内（英文关键词是 12 个字符）有否定词结束时，这个关键词不算数。距离从
/// 否定词的末尾算到关键词的开头。否定词只作用于落在它附近的关键词，不延伸到更远的关键词。
fn is_negated(text: &str, start: usize, word: &str) -> bool {
    let window = if word.is_ascii() {
        NEGATION_WINDOW_ENGLISH
    } else {
        NEGATION_WINDOW
    };
    let before = &text[..start];
    NEGATION_WORDS.iter().any(|negation| {
        before
            .match_indices(negation)
            // 否定词的末尾到关键词开头之间的字符数。
            .any(|(negation_start, found)| {
                before[negation_start + found.len()..].chars().count() <= window
            })
    })
}
