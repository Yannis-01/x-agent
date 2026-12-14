//! context-history-prune 的数据结构：档位、粘性周期状态、决策与裁剪结果。

use crate::session::Message;
use serde::{Deserialize, Serialize};

/// 发送前历史裁剪采用的档位。
///
/// 变体顺序即档位强弱顺序（`None < Soft < Hard`），粘性取 max 依赖这一顺序。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryPruneStage {
    /// 本轮不裁剪。
    #[default]
    None,
    /// 软档：只裁超过单结果门槛的长结果，保留头尾。
    Soft,
    /// 硬档：只保留头部，保护窗口更短。
    Hard,
}

impl HistoryPruneStage {
    /// 档位强弱序号：`None=0`、`Soft=1`、`Hard=2`。
    pub fn rank(self) -> u8 {
        match self {
            Self::None => 0_u8,
            Self::Soft => 1_u8,
            Self::Hard => 2_u8,
        }
    }
}

/// 裁剪周期状态（粘性标记），按会话持有。
///
/// 档位在本周期内只置位一次，已置位档位的投影对后续请求保持粘性；压缩完成、会话重置或
/// 会话关闭后无条件重置。布尔赋值天然幂等，重置没有修订比较。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleState {
    /// 软档已应用。
    pub soft_applied: bool,
    /// 硬档已应用。
    pub hard_applied: bool,
}

impl CycleState {
    /// 本周期已应用的最高档位。
    pub fn applied_stage(self) -> HistoryPruneStage {
        if self.hard_applied {
            HistoryPruneStage::Hard
        } else if self.soft_applied {
            HistoryPruneStage::Soft
        } else {
            HistoryPruneStage::None
        }
    }

    /// 按决策档位置位：硬档决策同时置位软档（`hard` 决策含双置位）。
    pub fn mark_applied(&mut self, stage: HistoryPruneStage) {
        match stage {
            HistoryPruneStage::None => {}
            HistoryPruneStage::Soft => self.soft_applied = true,
            HistoryPruneStage::Hard => {
                self.soft_applied = true;
                self.hard_applied = true;
            }
        }
    }
}

/// 达到档位但没有裁剪任何内容的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoopReason {
    /// 压力估算不可用（计量服务缺席或估算出错），消息原样发送。
    EstimateFailed,
    /// 压力低于软档阈值。
    BelowThreshold,
    /// 达到档位但无可裁内容：全在保护窗口、全低于单结果门槛或没有只读工具结果。
    NoCandidates,
}

impl NoopReason {
    /// 供日志与单测断言的稳定标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EstimateFailed => "estimate_failed",
            Self::BelowThreshold => "below_threshold",
            Self::NoCandidates => "no_candidates",
        }
    }
}

/// 本轮档位决策；粘性投影取它与本周期已应用档位的较大者。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PruneDecision {
    /// 不裁剪，附原因。
    Noop(NoopReason),
    /// 软档。
    Soft,
    /// 硬档。
    Hard,
}

impl PruneDecision {
    /// 决策对应的档位；`Noop` 为 `None`。
    pub fn stage(self) -> HistoryPruneStage {
        match self {
            Self::Noop(_) => HistoryPruneStage::None,
            Self::Soft => HistoryPruneStage::Soft,
            Self::Hard => HistoryPruneStage::Hard,
        }
    }
}

/// 裁剪周期被重置的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CycleResetReason {
    /// 压缩成功完成。
    CompactCompleted,
    /// 手动压缩成功完成。
    ManualCompactCompleted,
    /// 会话重置。
    SessionReset,
    /// 错误恢复。
    ErrorRecovery,
    /// 会话关闭（本插件自清，不来自 `compact/completed`）。
    SessionClosed,
}

impl CycleResetReason {
    /// 供遥测事件携带的稳定标识（对齐设计的原因枚举）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CompactCompleted => "compact_completed",
            Self::ManualCompactCompleted => "manual_compact_completed",
            Self::SessionReset => "session_reset",
            Self::ErrorRecovery => "error_recovery",
            Self::SessionClosed => "session_closed",
        }
    }
}

/// 发送前历史裁剪的结果：投影后的消息、生效档位与裁剪统计。
///
/// 投影以非持久化副本写回内存消息视图（`is_persist=false`），重放时按转录重建，持久化
/// 转录原样保留（`projection_only`）。
#[derive(Clone, Debug)]
pub struct HistoryPruneResult {
    /// 投影后的消息序列；未裁剪时是原消息的副本。
    pub messages: Vec<Message>,
    /// 实际生效的档位；未裁剪任何内容时为 [`HistoryPruneStage::None`]。
    pub stage: HistoryPruneStage,
    /// 估算释放的输入 token（文本按字符数折算，图片按 base64 字节折算）。
    pub estimated_tokens_freed: u64,
    /// 软档文本裁剪的结果条数。
    pub soft_trimmed_results: u32,
    /// 硬档文本裁剪的结果条数。
    pub hard_trimmed_results: u32,
}

impl HistoryPruneResult {
    /// 未裁剪的结果：消息原样、档位 `None`、统计归零。
    pub fn unchanged(messages: &[Message]) -> Self {
        Self::unchanged_stage(messages, HistoryPruneStage::None)
    }

    /// 未新增裁剪、但本周期已有生效档位的结果：消息原样、保留粘性档位、统计归零。
    ///
    /// 投影已经在内存视图里生效，调用方可据此断言"本周期仍处于该档位"。
    pub fn unchanged_stage(messages: &[Message], stage: HistoryPruneStage) -> Self {
        Self {
            messages: messages.to_vec(),
            stage,
            estimated_tokens_freed: 0_u64,
            soft_trimmed_results: 0_u32,
            hard_trimmed_results: 0_u32,
        }
    }

    /// 是否实际裁剪了内容（`didPrune`）；只有它为真才置位周期状态。
    pub fn did_prune(&self) -> bool {
        self.soft_trimmed_results > 0_u32 || self.hard_trimmed_results > 0_u32
    }
}
