//! Experience feedback detection and index entry updates.

use std::path::Path;

use context_management_contracts::memory::{
    ExperienceIndex, FeedbackResult, FeedbackType, MemoryError, MemoryStats,
};

use crate::memory_experience::frontmatter::now_ms;

/// Strong negative patterns (64).
pub const STRONG_NEGATIVE_PATTERNS: &[&str] = &[
    "不是这个经验",
    "这个经验不对",
    "经验不对",
    "经验没用",
    "经验没有用",
    "这个经验没用",
    "经验错了",
    "经验有误",
    "经验不准确",
    "经验过时",
    "经验不适用",
    "经验误导",
    "误导我",
    "不要用这个经验",
    "别用这个经验",
    "这个经验不行",
    "经验不行",
    "经验太差",
    "完全没用",
    "一点用没有",
    "胡说八道",
    "瞎说",
    "不对不对",
    "错误经验",
    "错误引导",
    "被误导",
    "没帮助",
    "没有帮助",
    "毫无帮助",
    "不相关",
    "答非所问",
    "牛头不对马嘴",
    "不靠谱",
    "不可靠",
    "不要参考",
    "别参考",
    "经验是错的",
    "经验内容错误",
    "经验与事实不符",
    "与事实不符",
    "不准确",
    "太宽泛",
    "不具体",
    "没解决",
    "没有解决",
    "解决不了",
    "没有用",
    "没用",
    "bad experience",
    "wrong experience",
    "incorrect experience",
    "not helpful",
    "useless experience",
    "misleading",
    "outdated experience",
    "does not apply",
    "irrelevant",
    "bad advice",
    "wrong approach",
    "not relevant",
    "ignore that experience",
    "that experience was wrong",
    "this is wrong",
    "completely wrong",
];

/// Weak negative patterns (12).
pub const WEAK_NEGATIVE_PATTERNS: &[&str] = &[
    "不对",
    "不好",
    "不行",
    "错了",
    "不需要",
    "多余",
    "有问题",
    "不合适",
    "有误",
    "不太准确",
    "不要",
    "不太对",
];

/// Positive patterns (15).
pub const POSITIVE_PATTERNS: &[&str] = &[
    "有用",
    "好用",
    "正确",
    "对了",
    "很准",
    "谢谢",
    "感谢",
    "有效",
    "解决了",
    "有帮助",
    "很棒",
    "不错",
    "靠谱",
    "准确",
    "学到了",
];

const EXPLICIT_REFERRALS: &[&str] = &[
    "引用的经验",
    "这个经验",
    "那条经验",
    "上次的经验",
    "之前的经验",
    "前面的经验",
    "经验里",
    "经验中",
    "experience",
];

fn has_prerequisite(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("经验") || lower.contains("experience")
}

fn has_explicit_referral(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    EXPLICIT_REFERRALS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

fn first_match<'a>(message: &str, patterns: &'a [&str]) -> Option<&'a str> {
    let lower = message.to_ascii_lowercase();
    patterns
        .iter()
        .find(|pattern| lower.contains(**pattern))
        .copied()
}

/// Detect feedback polarity in a user message.
pub fn detect_feedback(message: &str) -> Option<FeedbackResult> {
    if !has_prerequisite(message) {
        return None;
    }
    if let Some(pattern) = first_match(message, STRONG_NEGATIVE_PATTERNS) {
        return Some(FeedbackResult {
            feedback_type: FeedbackType::Negative,
            matched_pattern: pattern.to_owned(),
            target_files: Vec::new(),
        });
    }
    if has_explicit_referral(message)
        && let Some(pattern) = first_match(message, WEAK_NEGATIVE_PATTERNS)
    {
        return Some(FeedbackResult {
            feedback_type: FeedbackType::Negative,
            matched_pattern: pattern.to_owned(),
            target_files: Vec::new(),
        });
    }
    if let Some(pattern) = first_match(message, POSITIVE_PATTERNS) {
        return Some(FeedbackResult {
            feedback_type: FeedbackType::Positive,
            matched_pattern: pattern.to_owned(),
            target_files: Vec::new(),
        });
    }
    None
}

fn matches_hit(entry_filename: &str, hit: &str) -> bool {
    if entry_filename == hit {
        return true;
    }
    Path::new(hit)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == entry_filename)
}

/// Normalize hit paths to unique stat/index filenames.
pub(crate) fn hit_filenames(hit_paths: &[String]) -> Vec<String> {
    let mut filenames = Vec::new();
    for hit in hit_paths {
        let filename = Path::new(hit)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(hit);
        if filename.is_empty() || filenames.iter().any(|seen| seen == filename) {
            continue;
        }
        filenames.push(filename.to_owned());
    }
    filenames
}

/// Record positive feedback in `_recallStats.json` by incrementing recall counts
/// and refreshing the positive-feedback timestamp.
pub(crate) fn record_positive_feedback_stats(
    memory_dir: &str,
    hit_paths: &[String],
) -> Result<(), MemoryError> {
    let filenames = hit_filenames(hit_paths);
    if filenames.is_empty() {
        return Ok(());
    }
    let stats_exists = Path::new(memory_dir).join("_recallStats.json").exists();
    let mut stats = match crate::memory_stats::read_memory_stats(memory_dir) {
        Ok(stats) => stats,
        Err(MemoryError::StatsUnavailable) if !stats_exists => MemoryStats::new(),
        Err(error) => return Err(error),
    };
    let now = now_ms();
    for filename in filenames {
        let entry = stats.entry(filename).or_default();
        entry.recall_count = entry.recall_count.saturating_add(1_i32);
        entry.last_positive_feedback_at_ms = now;
    }
    crate::memory_stats::write_memory_stats(memory_dir, &stats)
}

/// Apply feedback to index entries and return affected filenames.
pub fn apply_to_index(
    index: &mut ExperienceIndex,
    hit_paths: &[String],
    result: &FeedbackResult,
) -> Vec<String> {
    let mut affected = Vec::new();
    for entry in &mut index.entries {
        let matched = hit_paths
            .iter()
            .any(|hit| matches_hit(&entry.filename, hit));
        if !matched {
            continue;
        }
        match result.feedback_type {
            FeedbackType::Negative => {
                entry.low_quality_recall_count =
                    entry.low_quality_recall_count.saturating_add(1_u32);
            }
            FeedbackType::Positive => {
                entry.positive_feedback = true;
            }
        }
        affected.push(entry.filename.clone());
    }
    affected
}
