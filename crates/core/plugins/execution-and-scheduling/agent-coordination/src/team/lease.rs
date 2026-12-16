//! 分屏成员的租约模型与 leader 侧判死。
//!
//! 跨进程成员不能再用 `AgentRuntimeService::status()` 观察：leader 看不到成员的进程内状态。租约
//! 是唯一能同时回答"进程还活着吗"与"循环还在动吗"的证据，由成员宿主**单写者**写、leader 只读。
//!
//! # 两个计数器，不是一个时间戳
//!
//! 只有"我还在"一个字段的租约区分不了两种完全不同的故障：进程死了，和进程活着但主循环死锁。
//! 前者靠 `expires_at` 过期发现，后者靠 `progress_seq` / `last_progress_at` 停滞发现；两者都必须
//! 能单独判死，因此字段分开。`05-liveness-and-heartbeat.md` §4.1.2 已经定过这条口径，本模块把它
//! 落成纯函数。
//!
//! # 判定顺序（固定）
//!
//! 1. `phase = crashed`：立即判死，不看阈值（成员自己已经报过崩溃）；
//! 2. `boot_id` 不匹配或 `pid` 不存在：进程级判死（机器重启后的 pid 复用、进程被强杀）；
//! 3. `expires_at` 已过期：进程级判死（心跳停了）；
//! 4. `phase = idle`：永不判死（安静是正常态），只给陈旧度；
//! 5. 从未记录过进展：判死（年龄无界）；
//! 6. 进展年龄超过该阶段阈值：先记陈旧；超过阈值 + 缓冲判死。
//!
//! # 读不到 ≠ 成员死了
//!
//! 本模块只处理**读到的**租约。读失败、JSON 损坏由调用方按"不判死、记诊断、下轮重试"处理——
//! 那与"档案损坏保留原件"是同一条原则：证据缺失不能当成死亡证据。

use agent_coordination_contracts::team::{HeartbeatThresholds, MemberPhase, RuntimeBackend};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// 一份成员租约：成员宿主的心跳任务每 15 秒原子替换一次。
///
/// 字段顺序与设计文档 §10.1 一致。所有字段都必须能在成员重启后重建：`attempt` 区分执行代次，
/// `boot_id` 防机器重启后的 pid 复用。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MemberLease {
    /// 该租约属于哪个执行代次；与任务登记的 `attempt` 对齐，旧代次不得冒充新代次。
    pub attempt: u64,
    /// 上一次续约的时间。
    pub renewed_at: DateTime<Utc>,
    /// 租约过期时间：正常续约时等于 `renewed_at + 3 × 15s`。
    pub expires_at: DateTime<Utc>,
    /// 成员循环当前阶段。
    pub phase: MemberPhase,
    /// 循环进展序号：只在 `TurnStart` / `After{tool_calls}` / `TurnEnd` 推进。
    pub progress_seq: u64,
    /// 最近一次进展的时间；`None` 表示从未记录（按判死处理）。
    pub last_progress_at: Option<DateTime<Utc>>,
    /// 成员宿主进程号。
    pub pid: u32,
    /// 机器启动标识；用于识别机器重启后的 pid 复用。旧租约没有该字段时按 `None` 读。
    #[serde(default)]
    pub boot_id: Option<String>,
    /// tmux pane 标识（iTerm2 可能为空）：终止时用来精确关闭终端页。
    #[serde(default)]
    pub pane_id: Option<String>,
    /// 成员实际使用的后端（`tmux` / `iterm2`）。
    pub backend: RuntimeBackend,
}

/// leader 能拿到的进程身份事实。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnerFacts {
    /// `pid` 指向的进程是否仍然存在。
    pub pid_alive: bool,
    /// 租约里的 `boot_id` 是否与当前机器一致；租约没有记录时按 `true` 处理（无法证伪）。
    pub boot_id_matches: bool,
}

impl OwnerFacts {
    /// 假定进程与机器都正常；用于只看进展的用例与"无法观察"的宿主。
    pub const fn alive() -> Self {
        Self {
            pid_alive: true,
            boot_id_matches: true,
        }
    }
}

/// 判死原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseDeath {
    /// 成员自己上报了崩溃阶段。
    Crashed,
    /// 进程不存在，或 `boot_id` 与当前机器不符（机器重启后 pid 被复用）。
    OwnerGone,
    /// 租约过期：心跳停了。
    Expired,
    /// 从未记录过进展：年龄无界。
    ProgressUnknown,
    /// 进展停滞超过该阶段阈值 + 缓冲。
    ProgressStalled,
}

impl LeaseDeath {
    /// 返回稳定的小写下划线写法，用于日志属性与展示。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Crashed => "crashed",
            Self::OwnerGone => "owner_gone",
            Self::Expired => "expired",
            Self::ProgressUnknown => "progress_unknown",
            Self::ProgressStalled => "progress_stalled",
        }
    }
}

/// 一次租约判定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LeaseReport {
    /// 由租约给出的成员阶段。
    pub phase: MemberPhase,
    /// 是否仍然存活。
    pub alive: bool,
    /// 超过该阶段阈值、但仍在缓冲内的时长（毫秒）；未超阈值或已判死时为 `None`。
    pub stale_for_ms: Option<u64>,
    /// 判死原因；存活时为 `None`。
    pub death: Option<LeaseDeath>,
}

/// 按一份租约判定成员是否存活。
///
/// `now` 由调用方给（leader 的巡检时刻），本函数不读时钟，因此结果确定、可断言边界值。
///
/// # 规则
///
/// 见模块文档的固定顺序。进展年龄**严格大于**阈值才算陈旧：正好等于阈值的时刻仍按健康处理，
/// 与进程内 `team/liveness.rs` 的边界口径一致。
pub fn evaluate_lease(
    lease: &MemberLease,
    now: DateTime<Utc>,
    owner: OwnerFacts,
    thresholds: &HeartbeatThresholds,
) -> LeaseReport {
    let report = |alive: bool, stale_for_ms: Option<u64>, death: Option<LeaseDeath>| LeaseReport {
        phase: lease.phase,
        alive,
        stale_for_ms,
        death,
    };
    if lease.phase == MemberPhase::Crashed {
        return report(false, None, Some(LeaseDeath::Crashed));
    }
    if !owner.boot_id_matches || !owner.pid_alive {
        return report(false, None, Some(LeaseDeath::OwnerGone));
    }
    if lease.expires_at <= now {
        return report(false, None, Some(LeaseDeath::Expired));
    }
    if lease.phase == MemberPhase::Idle {
        // 空闲不判死；陈旧度仍可计量，界面能据此显示"安静了多久"。
        return report(true, stale_for_ms(lease, now, thresholds), None);
    }
    let Some(last_progress_at) = lease.last_progress_at else {
        return report(false, None, Some(LeaseDeath::ProgressUnknown));
    };
    let age = age_millis(last_progress_at, now);
    let threshold = threshold_for(lease.phase, thresholds);
    let grace = millis(thresholds.grace);
    if age > threshold.saturating_add(grace) {
        return report(false, None, Some(LeaseDeath::ProgressStalled));
    }
    report(true, stale_for_ms(lease, now, thresholds), None)
}

/// 计算"超过该阶段阈值"的陈旧度；未超过或无法计算时为 `None`。
fn stale_for_ms(
    lease: &MemberLease,
    now: DateTime<Utc>,
    thresholds: &HeartbeatThresholds,
) -> Option<u64> {
    let last_progress_at = lease.last_progress_at?;
    let age = age_millis(last_progress_at, now);
    let threshold = threshold_for(lease.phase, thresholds);
    age.checked_sub(threshold).filter(|overage| *overage > 0)
}

/// 一个阶段的失联阈值（毫秒）。
///
/// 与进程内判定共用同一张表：分屏成员不另立阈值，否则同一个成员换后端就换了判死口径。
fn threshold_for(phase: MemberPhase, thresholds: &HeartbeatThresholds) -> u64 {
    millis(match phase {
        MemberPhase::Spawning => thresholds.spawning,
        MemberPhase::Querying => thresholds.querying,
        MemberPhase::ToolRunning => thresholds.tool_running,
        MemberPhase::Idle => thresholds.idle,
        MemberPhase::Terminating => thresholds.terminating,
        // 崩溃在阈值比较之前就被处理了；给 0 只是让映射保持完整。
        MemberPhase::Crashed => std::time::Duration::ZERO,
    })
}

/// 两个 UTC 时刻之间的毫秒数；负值（时钟回拨）按 0 处理。
fn age_millis(last_progress_at: DateTime<Utc>, now: DateTime<Utc>) -> u64 {
    let age = now.signed_duration_since(last_progress_at);
    u64::try_from(age.num_milliseconds()).unwrap_or(0).max(0)
}

/// 把时长换成毫秒；超出 `u64` 的极端值按饱和处理。
fn millis(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "../../tests/unit/team/lease/tests.rs"]
mod tests;
