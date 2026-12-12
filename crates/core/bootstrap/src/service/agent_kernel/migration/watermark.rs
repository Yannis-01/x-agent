//! 迁移水印（PR-8，adapters_and_migration.md 5.1 MigrationWatermark）。
//!
//! 记录已导入的遗留位置（转录修订、检查点 seal、副作用/审批对象身份），
//! 支持增量续读与幂等重读：同键同文跳过，同键异文登记冲突且不覆盖原水印
//! （5.2：同一来源对象的幂等导入以来源类别、身份和正文摘要核对）。
//! 水印是迁移元数据，不充当 journal cursor，不写内核 RunStore。

use std::collections::BTreeMap;

use core_contracts::TurnId;
use serde::Serialize;

/// 遗留来源类别。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegacySourceKind {
    /// 转录消息（位置＝修订号）。
    Transcript,
    /// 持久 Turn（位置＝旧 Turn 标识）。
    Turn,
    /// 签名检查点（位置＝旧 Turn@等待版本，内容含 seal 摘要）。
    Checkpoint,
    /// 副作用记录（位置＝调用标识）。
    Effect,
    /// 审批记录（位置＝审批标识）。
    Approval,
}

/// 一条迁移水印：来源类别＋来源位置＋内容摘要＋目标 Turn 写域。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Watermark {
    /// 来源类别。
    pub source_kind: LegacySourceKind,
    /// 来源会话。
    pub session_id: String,
    /// 来源位置（类别内唯一的对象身份或修订号）。
    pub position: String,
    /// 已导入规范化内容的 SHA-256 摘要（幂等核对依据）。
    pub content_digest: String,
    /// 关联的目标 Turn 写域（转录为会话级时为空）。
    pub target_turn_id: Option<TurnId>,
}

/// 幂等核对结论。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatermarkCheck {
    /// 首次导入，已记录水印。
    New,
    /// 同键同文：幂等重读，跳过且不改动水印。
    Idempotent,
    /// 同键异文：冲突，保留原水印，不静默覆盖。
    Conflict,
}

/// 进程内水印登记簿：按 (来源类别, 会话, 位置) 索引。
#[derive(Default)]
pub struct WatermarkRegistry {
    marks: BTreeMap<(LegacySourceKind, String, String), Watermark>,
}

impl WatermarkRegistry {
    /// 构造空登记簿。
    pub fn new() -> Self {
        Self::default()
    }

    /// 核对并记录一条水印：同键同文幂等，同键异文冲突且保留原值。
    pub fn check_and_record(&mut self, mark: Watermark) -> WatermarkCheck {
        let key = (
            mark.source_kind,
            mark.session_id.clone(),
            mark.position.clone(),
        );
        match self.marks.get(&key) {
            Some(existing) if existing.content_digest == mark.content_digest => {
                WatermarkCheck::Idempotent
            }
            Some(_) => WatermarkCheck::Conflict,
            None => {
                self.marks.insert(key, mark);
                WatermarkCheck::New
            }
        }
    }

    /// 会话转录水印的最大修订（增量续读位置）；无转录水印时为空。
    pub fn transcript_head(&self, session_id: &str) -> Option<u64> {
        self.marks
            .iter()
            .filter(|((kind, session, _), _)| {
                *kind == LegacySourceKind::Transcript && session == session_id
            })
            .filter_map(|((_, _, position), _)| position.parse::<u64>().ok())
            .max()
    }

    /// 会话的全部水印（按类别/位置稳定排序）。
    pub fn marks_for(&self, session_id: &str) -> Vec<Watermark> {
        self.marks
            .iter()
            .filter(|((_, session, _), _)| session == session_id)
            .map(|(_, mark)| mark.clone())
            .collect()
    }
}
