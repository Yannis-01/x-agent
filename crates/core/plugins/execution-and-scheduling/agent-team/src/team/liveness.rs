//! 存活判定层：由运行时事实推导阶段，并按"最近一次可见进展 + 分级阈值 + 缓冲"判死。
//!
//! # 判据是"多久没有进展"，不是"status 是否忙碌"
//!
//! `status()` 在卡住期间会一直是 `Busy`，它区分不了"正在思考/执行"与"卡在某个 await 上"。能区分
//! 的只有**进展的年龄**（多久没看到 `loop-stage` / `session.*`）与**最近一次事件属于哪个阶段**。
//! 因此判定口径是"最近一次可见进展 + 该阶段的阈值"，`AgentStatus` 只用来判断"是否还在跑"。
//!
//! # 阶段推导（映射不到任何一行时按查询中处理）
//!
//! | 运行时事实 | 阶段 |
//! |---|---|
//! | `AgentStatus::Creating` | [`MemberPhase::Spawning`] |
//! | `AgentStatus::Disposing` | [`MemberPhase::Terminating`] |
//! | `AgentStatus::Idle` | [`MemberPhase::Idle`] |
//! | `AgentStatus::Running` / `Pending` / `Aborting`，且观测到的阶段是查询中或工具执行 | 照抄该阶段 |
//! | 同上，但没有观测到阶段（或阶段不是这两种） | [`MemberPhase::Querying`] |
//! | 其余（本期只有 `Disposed`） | [`MemberPhase::Querying`] + 一条 `WARN`（由 [`evaluate`] 记） |
//!
//! 规则里有两处刻意的"不猜"：
//!
//! - **不猜空闲**：把"卡住"读成"空闲"会让判死永久失效——空闲永不判死。因此没有观测到阶段时一律
//!   按查询中处理，宁可多等一个 300s 阈值，也不谎报健康。
//! - **不照抄过期阶段**：观测到的阶段可能是崩溃或终止，它们在阈值表里没有"等多久"的含义，因此
//!   `Running` 下只接受查询中与工具执行两种。
//!
//! 推导本身是纯函数；"映射不到任何一行"的诊断由 [`evaluate`] 记，且**每次评估至多一条**——日志
//! 跟着"一次评估"走，同一份稳态观测反复评估就会反复各记一条（调用方每次巡检都调一次
//! [`evaluate`]，因此日志也是每次巡检一条）。
//!
//! 崩溃（[`MemberPhase::Crashed`]）不在上表里：本期 `AgentStatus` 没有故障变体，实例故障由
//! `session.error` / `AgentError::InstanceFaulted` 侧以"观测到崩溃阶段"的形式送达，见
//! [`evaluate`] 的立即判定。
//!
//! # 阈值与缓冲
//!
//! 阈值取 [`HeartbeatThresholds`]（设计约定 60s / 300s / 600s / 60s / 30s，缓冲 30s）：
//!
//! - 超过该阶段的**原始阈值**：记 `stale_for_ms`（超阈值多远），成员**仍然存活**；
//! - 年龄**正好等于**阈值不算超阈值（`stale_for_ms` 仍为 `None`）：判据是严格大于；
//! - 超过"原始阈值 + 缓冲"：判死（`alive = false`）；
//! - 没有任何进展记录：年龄无界，按判死处理（算不出毫秒数，因此 `stale_for_ms` 为 `None`）；
//! - 崩溃：**立即**判死，不经过阈值与缓冲（`stale_for_ms` 为 `None`）；
//! - 空闲：**永不**判死（安静是正常态），`stale_for_ms` 只用于界面上的陈旧度提示。
//!
//! 缓冲的语义是"超阈值后还有一次机会"：缓冲期内收到新进展就撤销处置，这正是调用方每次巡检重算
//! 的动机——本层不保存任何状态，判死永远是"按当前观测重新算一遍"。
//!
//! # 确定性
//!
//! 本层**不读** `Instant::now()`：`now` 与 `last_progress` 都由调用方给（单调时钟）。同一份输入
//! 永远得到同一份报告，因此用例可以断言边界值（300s 整不算超阈值、330s 整仍在缓冲内），也不受
//! 系统时间跳变影响。
//!
//! # 能力边界
//!
//! 本期只覆盖进程内成员：判死是"基于进展的看门狗 + 协作式取消"，能覆盖"不再产生进展"，不能覆盖
//! "持续产生进展但永不结束"，也不能强制停下不响应取消的用户态代码。分屏后端（跨进程）需要租约
//! 文件与两个计数器，届时复用同一张阈值表，只是"进展"从内存投影改读租约。

use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{AgentSnapshot, AgentStatus};
use agent_team_contracts::team::{HeartbeatThresholds, LivenessReport, MemberPhase};

/// 一次评估所需的进程内观测。
///
/// 五个字段都是"当前这一刻的观测"：本层不缓存，也不持有状态，因此调用方每次巡检都要把观测重新
/// 填进来（尤其是 `now` 与 `last_progress`）。
#[derive(Clone, Copy, Debug)]
pub struct LivenessInput<'a> {
    /// 运行时快照。
    pub snapshot: &'a AgentSnapshot,
    /// 最近一次观测到的阶段（由 loop-stage 事件维护）；`None` 表示还没有观测。
    pub stage: Option<MemberPhase>,
    /// 最近一次可见进展的时刻（单调时钟）。
    pub last_progress: Option<Instant>,
    /// 现在（单调时钟）。
    pub now: Instant,
    /// 成员名：由报告带回（契约的 [`LivenessReport::member_name`]），本层没有别的名字来路。
    ///
    /// 借一个 `&'a str` 而不是 `String`：调用方每次巡检都重新构造输入，逐次拷贝成员名没有意义；
    /// 借用也让本结构保持 `Copy`（`LivenessReport` 里才持有拥有所有权的名字）。
    pub member_name: &'a str,
}

/// 由运行时信号推导阶段；映射不到任何一行时按 [`MemberPhase::Querying`] 处理。
///
/// `stage` 是调用方维护的"最近一次观测到的阶段"：只有它是查询中或工具执行时才被照抄（见模块文档
/// 的映射表）。**纯函数**：没有日志、没有 IO、不读时钟；"映射不到任何一行"的诊断由 [`evaluate`]
/// 记（每次评估至多一条），因为诊断属于"一次评估"而不是阶段推导——本函数被反复调用也不会记日志。
pub fn derive_phase(snapshot: &AgentSnapshot, stage: Option<MemberPhase>) -> MemberPhase {
    match status_row(snapshot.agent_state.agent_status) {
        // `Running`/`Pending`/`Aborting` 只给出"查询中"这一基础行，真正的阶段由观测细化。
        Some(MemberPhase::Querying) => match stage {
            // 只有这两种阶段说明"正在干活"；崩溃与退出在阈值表里没有等待时长。
            Some(phase @ (MemberPhase::Querying | MemberPhase::ToolRunning)) => phase,
            _ => MemberPhase::Querying,
        },
        Some(phase) => phase,
        None => MemberPhase::Querying,
    }
}

/// 判定一份观测是否已经失联，并给出可计量的滞后。
///
/// 判定顺序固定：崩溃立即判死 → 空闲永不判死 → 按阶段阈值与缓冲比较进展年龄（见模块文档）。
/// `stale_for_ms` 只在年龄**严格大于**该阶段原始阈值时才有值：正好等于阈值仍是 `None`。
/// 报告里的 `phase` 是推导出的阶段；`stage` 观测到崩溃时，报告就是崩溃（即使 `AgentStatus` 仍说
/// 实例在跑——它还没来得及反映故障）。
///
/// 运行时状态映射不到阈值表任何一行时，本函数记**一条** `WARN`（属性只放状态的变体名，不含路径与
/// 上游原文）：诊断跟着"一次评估"走，而不是跟着 `derive_phase` 走——`derive_phase` 本身从不记
/// 日志，同一份稳态观测每评估一次就各记一条（这是有意的：巡检没有别的通道报告未知状态）。
///
/// 没有 `Instant::now()`：`input.now` 与 `input.last_progress` 由调用方给，因此结果是确定的。
pub fn evaluate(input: &LivenessInput<'_>, thresholds: &HeartbeatThresholds) -> LivenessReport {
    let status = input.snapshot.agent_state.agent_status;
    if status_row(status).is_none() {
        // 每次评估至多一条：`derive_phase` 保持纯函数，调用方也不必自己判断"要不要报"。
        agent_telemetry::event!(
            Warn,
            "an agent status without a liveness phase row was read as querying",
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            status = ?status,
            "an agent status without a liveness phase row was read as querying"
        );
    }
    let derived = derive_phase(input.snapshot, input.stage);
    // 崩溃是立即判定：观测到的阶段比 `AgentStatus` 更早反映故障，因此两者任一为崩溃即崩溃。
    let phase = if derived == MemberPhase::Crashed || input.stage == Some(MemberPhase::Crashed) {
        MemberPhase::Crashed
    } else {
        derived
    };
    let report = |alive: bool, stale_for_ms: Option<u64>| LivenessReport {
        member_name: input.member_name.to_owned(),
        phase,
        alive,
        stale_for_ms,
    };
    if phase == MemberPhase::Crashed {
        // 立即判定，没有可计量的滞后：连"刚刚还有进展"也不能救。
        return report(false, None);
    }
    let threshold = threshold_for(phase, thresholds);
    let Some(last_progress) = input.last_progress else {
        // 从来没有观测到进展：年龄无界，因此已超阈值并已过缓冲，判死；算不出毫秒数。
        // 空闲是唯一的例外：安静本身不是失联。
        return report(phase == MemberPhase::Idle, None);
    };
    let age = input.now.saturating_duration_since(last_progress);
    // 刚过原始阈值但还在缓冲内只是"陈旧"：给出超阈值的时长，让界面能显示"卡了多久"。
    let stale_for_ms = age
        .checked_sub(threshold)
        .filter(|overage| !overage.is_zero())
        .map(millis);
    // 缓冲用完才判死；空闲永不判死，它的阈值只服务 `stale_for_ms`。
    let alive = phase == MemberPhase::Idle || age <= threshold + thresholds.grace;
    report(alive, stale_for_ms)
}

/// 一个运行时状态在阈值表里对应的阶段；`None` 表示映射不到任何一行。
///
/// `Running`/`Pending`/`Aborting` 只给出"查询中"这一基础行，真正的阶段由 [`derive_phase`] 结合
/// 观测到的阶段细化。这个映射只有一份：阶段推导与"要不要记诊断"都读它，因此契约新增
/// `AgentStatus` 变体时不会出现"推导按新规矩、日志按旧规矩"的漂移。
fn status_row(status: AgentStatus) -> Option<MemberPhase> {
    match status {
        AgentStatus::Creating => Some(MemberPhase::Spawning),
        AgentStatus::Disposing => Some(MemberPhase::Terminating),
        AgentStatus::Idle => Some(MemberPhase::Idle),
        AgentStatus::Running | AgentStatus::Pending | AgentStatus::Aborting => {
            Some(MemberPhase::Querying)
        }
        _ => None,
    }
}

/// 一个阶段的原始失联阈值。
///
/// 崩溃的阈值是 0：它在阈值比较**之前**就被处理了（立即判死），这里给 0 只是让映射保持完整。
fn threshold_for(phase: MemberPhase, thresholds: &HeartbeatThresholds) -> Duration {
    match phase {
        MemberPhase::Spawning => thresholds.spawning,
        MemberPhase::Querying => thresholds.querying,
        MemberPhase::ToolRunning => thresholds.tool_running,
        MemberPhase::Idle => thresholds.idle,
        MemberPhase::Terminating => thresholds.terminating,
        MemberPhase::Crashed => Duration::ZERO,
    }
}

/// 把时长换成毫秒；超出 `u64` 的极端值按饱和处理，不 panic。
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "../../tests/unit/team/liveness/tests.rs"]
mod tests;
