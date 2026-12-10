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

/// 检查点策略的来源在对外格式里的取值。本实现只从目标文本推断策略（设计 D-39），所以存储的
/// 来源只会是这个值，对外格式里也只有这一个取值。
const POLICY_SOURCE_OBJECTIVE: &str = "objective";

/// 把内部的目标对象转成对外的格式。
///
/// 两个进程内字段不上对外格式。`revision` 在当前锁定的契约版本里还不是对外字段，本函数不设它。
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

/// 分句的标点。否定词只作用于它所在的那一分句。
const CLAUSE_SEPARATORS: &[char] = &[
    '，', '。', '；', '、', '！', '？', '：', ',', '.', ';', '!', '?', ':', '\n',
];

/// 从目标文本推断检查点策略。
///
/// 目标文本**同时**出现“阶段”类和“暂停或检查”类的关键词，并且“暂停或检查”类的关键词里至少
/// 有一个没有被否定时，返回“在阶段边界暂停”的策略；其余情况返回 `None`。中英文都识别，英文
/// 不区分大小写。关键词表见设计 7.6.1 节。
pub fn checkpoint_policy_from_objective(objective: &str) -> Option<GoalCheckpointPolicy> {
    // 统一转成小写再匹配，因此英文关键词不区分大小写；中文不受影响。位置都在小写后的文本里计算。
    let text = objective.to_lowercase();
    if !STAGE_WORDS.iter().any(|word| text.contains(word)) {
        return None;
    }
    let has_pause_word = PAUSE_WORDS.iter().any(|word| {
        text.match_indices(word)
            .any(|(start, _)| !is_negated(&text, start))
    });
    if !has_pause_word {
        return None;
    }
    Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: POLICY_SOURCE_OBJECTIVE.to_owned(),
    })
}

/// 从 `start` 开始的“暂停或检查”类关键词是否被否定。
///
/// 否定词出现在“暂停或检查”类关键词之前 8 个字符之内（英文关键词是 12 个字符）时，那个关键词
/// 不算数。距离从否定词的末尾算到关键词的开头。
///
/// 一个否定词往往管着连着的几个动作：“不用在每个阶段结束后停下来确认”否定的是“停下来”和
/// “确认”两件事，而后一个离否定词超过了 8 个字符。所以否定词的作用是这样判定的：它后面第一个
/// “暂停或检查”类关键词与它在同一分句里、距离在窗口之内时，否定成立，并且覆盖这一分句里后面的
/// 同类关键词。分句之间的标点截断否定词的作用。
fn is_negated(text: &str, start: usize) -> bool {
    // 本关键词所在分句的起点。起点之前开始的否定词属于前面的分句，管不到它。
    let clause = clause_start(text, start);
    let before = &text[..start];
    NEGATION_WORDS.iter().any(|negation| {
        before
            .match_indices(negation)
            .any(|(negation_start, found)| {
                if negation_start < clause {
                    return false;
                }
                negation_reaches(text, negation_start, negation_start + found.len())
            })
    })
}

/// 从 `negation_start` 开始的否定词是否作用于它后面的“暂停或检查”类关键词。
///
/// `negation_end` 是否定词的末尾。否定词后面第一个同类关键词与它在同一分句里，并且距离在窗口
/// 之内时，否定成立。
fn negation_reaches(text: &str, negation_start: usize, negation_end: usize) -> bool {
    let Some((anchor_start, anchor_word)) = first_pause_word(text, negation_end) else {
        return false;
    };
    if clause_start(text, anchor_start) > negation_start {
        return false;
    }
    let window = if anchor_word.is_ascii() {
        NEGATION_WINDOW_ENGLISH
    } else {
        NEGATION_WINDOW
    };
    text[negation_end..anchor_start].chars().count() <= window
}

/// `from` 之后开始的第一个“暂停或检查”类关键词：它的起点和关键词本身。
fn first_pause_word(text: &str, from: usize) -> Option<(usize, &str)> {
    PAUSE_WORDS
        .iter()
        .copied()
        .flat_map(|word| {
            text.match_indices(word)
                .map(move |(start, _)| (start, word))
        })
        .filter(|(start, _)| *start >= from)
        .min_by_key(|(start, _)| *start)
}

/// `start` 所在分句的起点：它之前最后一个分句标点之后的位置。
fn clause_start(text: &str, start: usize) -> usize {
    text[..start]
        .char_indices()
        .rev()
        .find(|(_, character)| CLAUSE_SEPARATORS.contains(character))
        .map_or(0, |(index, character)| index + character.len_utf8())
}
