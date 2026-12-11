//! goal 的状态文本：`/goal` 查询时显示的文本，以及替换目标之前的确认提示。
//!
//! 两段文字都直接显示给用户。状态文本的行结构对齐参考实现的 `formatGoalSummary`，用中文；
//! 替换确认提示保留设计 9.2.1 节给出的写法，其中的确认命令是用户要原样输入的。
//!
//! 本模块只做文本转换。

use crate::goal::state::{Goal, GoalStatus};

/// 没有目标时，状态文本里“状态”一行的内容。
const NO_STATUS: &str = "无";

/// 没有目标时建议的命令。
const NO_GOAL_COMMANDS: &str = "/goal <目标文本>、/goal --tokens 100k <目标文本>";

/// `/goal` 查询时显示的文本。
///
/// 依次是：标题、状态、目标文本、已用时长、已用 token、已评估轮数（评估过才有）、最近一次评估
/// 的结果（评估过才有）与它的理由（理由不为空才有，标题是“进度看板”）、检查点策略（策略是在
/// 阶段边界暂停时才有）、token 预算（设置了才有），以及按状态给出的可用命令。
///
/// 已用时长四舍五入到整秒、整分或整时；已用 token 四舍五入到整千或整百万，写作 K 或 M；token
/// 预算换算成 K 或 M 后四舍五入到一位小数。
pub fn status_text(goal: Option<&Goal>) -> String {
    let Some(goal) = goal else {
        return [
            "目标".to_owned(),
            format!("状态：{NO_STATUS}"),
            format!("可用命令：{NO_GOAL_COMMANDS}"),
        ]
        .join("\n");
    };

    let mut lines = vec![
        "目标".to_owned(),
        format!("状态：{}", status_name(goal.status)),
        format!("目标文本：{}", goal.objective),
        format!("已用时长：{}", format_time(goal.time_used_seconds)),
        format!("已用 token：{}", format_used_tokens(goal.tokens_used)),
    ];

    if goal.turns_evaluated > 0 {
        lines.push(format!("已评估轮数：{}", goal.turns_evaluated));
    }

    if let Some(evaluation) = &goal.latest_evaluation {
        lines.push(format!(
            "最近一次评估：{}",
            evaluation_name(&evaluation.result)
        ));
        // 理由为空时（例如评估失败）没有可以展示的进度：“进度看板”这一行和理由这一行都不输出，
        // 否则状态文本里会出现一个后面没有内容的标题。
        if !evaluation.reason.trim().is_empty() {
            lines.push("进度看板：".to_owned());
            lines.push(evaluation.reason.clone());
        }
    }

    if pauses_at_stage_boundaries(goal) {
        lines.push("检查点策略：在阶段边界暂停（从目标文本推断）".to_owned());
    }

    if let Some(budget) = goal.token_budget {
        lines.push(format!("token 预算：{}", format_budget(budget)));
    }

    lines.push(format!("可用命令：{}", commands(goal.status)));
    lines.join("\n")
}

/// 替换目标之前的确认提示（设计 9.2.1 节）。
///
/// 共五行：标题、当前的目标、新的目标、用来确认的命令，以及说明不执行确认命令就保留当前目标的
/// 一行。`token_budget` 有值时，确认命令里带上同样的预算：确认时要核对待替换记录的预算，命令
/// 与记录不一致就无法确认（设计 5.7.2 节）。
pub fn replacement_prompt(current: &str, new: &str, token_budget: Option<u64>) -> String {
    let tokens = token_budget
        .map(|budget| format!("--tokens {budget} "))
        .unwrap_or_default();
    [
        "Replace the current goal?".to_owned(),
        format!("Current: {current}"),
        format!("New: {new}"),
        format!("To confirm replacement, run: /goal --confirm {tokens}{new}"),
        "To keep the current goal, do not run the confirmation command.".to_owned(),
    ]
    .join("\n")
}

/// 目标的检查点策略是否是“在阶段边界暂停”。
fn pauses_at_stage_boundaries(goal: &Goal) -> bool {
    goal.checkpoint_policy
        .as_ref()
        .is_some_and(|policy| policy.stage_boundary_pause)
}

/// 状态在状态文本里的写法。
fn status_name(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "进行中",
        GoalStatus::Paused => "已暂停",
        GoalStatus::BudgetLimited => "预算用完",
        GoalStatus::Complete => "已达成",
    }
}

/// 评估结果在状态文本里的写法。
///
/// 结果是四个已知取值之一时给出对应的中文名；存储的结果不是其中之一时原样显示，不换成任何
/// 一个没有得出过的结论。
fn evaluation_name(result: &str) -> &str {
    match result {
        "satisfied" => "已达成",
        "needs_revision" => "需修订",
        "blocked" => "阻塞",
        "failed" => "评估失败",
        other => other,
    }
}

/// 按目标的状态给出当前可用的命令。
fn commands(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "/goal pause、/goal clear、/goal budget 200k",
        GoalStatus::Paused => "/goal resume、/goal clear",
        GoalStatus::BudgetLimited => "/goal budget 200k、/goal clear",
        GoalStatus::Complete => "/goal <目标文本>、/goal clear",
    }
}

/// 时长的写法：不足一分钟按秒，不足一小时按分，其余按时；分和时四舍五入到整数。
fn format_time(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", rounded(seconds, 60))
    } else {
        format!("{}h", rounded(seconds, 3_600))
    }
}

/// 已用 token 的写法：不足一千写原数，其余四舍五入到整数千或整百万，写作 K 或 M。
fn format_used_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 1_000_000 {
        format!("{}K", rounded(tokens, 1_000))
    } else {
        format!("{}M", rounded(tokens, 1_000_000))
    }
}

/// token 预算的写法：不足一千写原数，其余换算成 K 或 M 并保留一位小数，去掉小数部分的 `.0`。
fn format_budget(budget: u64) -> String {
    if budget < 1_000 {
        budget.to_string()
    } else if budget < 1_000_000 {
        one_decimal(budget, 1_000, "K")
    } else {
        one_decimal(budget, 1_000_000, "M")
    }
}

/// `value / unit` 四舍五入到整数。
fn rounded(value: u64, unit: u64) -> u64 {
    // 两个整数相除默认向下取整。把被除数与除数同时放大一倍，再给被除数加上一个除数，就等价于
    // 给商加上二分之一后向下取整，也就是四舍五入。用 `u128` 计算，放大不会溢出。
    ((u128::from(value) * 2 + u128::from(unit)) / (u128::from(unit) * 2)) as u64
}

/// `value / unit` 保留一位小数（四舍五入），后接 `suffix`；小数部分为 0 时只写整数部分。
fn one_decimal(value: u64, unit: u64, suffix: &str) -> String {
    // 以十分之一个单位为单位的整数：`round(value * 10 / unit)`。用 `u128` 计算，乘 10 不会溢出。
    let tenths = (u128::from(value) * 10 + u128::from(unit) / 2) / u128::from(unit);
    let (whole, fraction) = (tenths / 10, tenths % 10);
    if fraction == 0 {
        format!("{whole}{suffix}")
    } else {
        format!("{whole}.{fraction}{suffix}")
    }
}
