//! 孤儿团队回收：只删"可解析 + 非当前会话 + 无活跃成员 + 超过保留期"的团队目录。
//!
//! # 四条同时成立才删
//!
//! 回收是**破坏性**动作（整目录删除，不可恢复），因此判定按"宁可留下残留，也不得误删仍在使用的
//! 团队"设计。四条条件必须同时成立：
//!
//! 1. **档案可解析**：目录里有 `team.json` 且能解析成 [`TeamManifest`]。损坏或读不出来的档案
//!    保留为 [`RetainReason::Unreadable`]，**不删、不覆盖**——它是运维唯一能拿到的证据。
//! 2. **不属于当前会话**：`leader_session != Some(current_session)`。当前会话自己登记的团队由
//!    会话退出时的宿主清理收尾，不走这里。
//! 3. **没有活跃成员**：名册里每个成员的档案状态都是 [`MemberStatus::Idle`]，且运行时的对外状态
//!    **是** [`VisibilityStatus::Idle`]。`Busy` 与 [`VisibilityStatus::RequiresAction`] 都算活跃：
//!    后者正在等用户答复或审批，删掉团队会丢掉进行中的交互。这比裁决 R1 的"不是 `Busy`"更保守
//!    ——"不是 `Busy`"会把等待答复误读成空闲。任一条不满足就保留为
//!    [`RetainReason::ActiveMember`]。运行时明确回答"实例不在"（[`AgentError::NotFound`] /
//!    [`AgentError::Disposed`]）不算活跃——进程重启后成员实例本就不在，否则"下次启动"这条回收
//!    时机永远不会命中。其余运行时读失败按活跃处理（fail closed）：读不出来时不做破坏性动作。
//! 4. **超过保留期**：`created_at + retention_days <= now`（[`chrono::Utc::now`]）。保留期为 `0`
//!    表示**不做保留期门槛**，与年龄无关，但仍要求前三条成立。时间加法溢出（含保留期本身超出
//!    [`chrono::TimeDelta`] 能表示的范围）视为"永远不到期"，宁可留下残留。
//!
//! 判定顺序固定为"损坏 → 当前会话 → 活跃成员 → 保留期"：同一支团队同时违反多条时报告第一条，
//! 因此保留原因稳定、可断言。
//!
//! # 没有 `team.json` 的目录不算团队
//!
//! 团队根目录下可能有人建了别的目录（手工调试、残留半成品）。本层把"有目录但读不到 `team.json`"
//! 与"目录里没有 `team.json`"分开：前者由档案层报 `Unreadable` 并保留，后者**刻意不进入**扫描
//! 结果、也不出现在 [`OrphanSweeper::retained`] 里——它不是团队，回收层既没有档案可判定，也不该
//! 凭目录名删别人的目录。释放这类目录是运维动作，不是回收动作。
//!
//! # 两个入口与调用时机
//!
//! 本层只回答"按当前磁盘与运行时，这支团队是否满足四条"；"由谁在什么时候调用"由上层的两个入口
//! 区分，本层不自己判断时机：
//!
//! - [`OrphanSweeper::sweep`]：带一个"当前会话"，该会话名下的团队即使满足其它条件也保留。它服务
//!   宿主显式调用（`AgentTeam::cleanup_orphan_teams`）的启动期清理——调用方必须在确认没有别的
//!   活跃会话时调用。
//! - [`OrphanSweeper::sweep_all`]：不排除任何会话。插件装配（activation）时由
//!   `TeamCoordinator::sweep_orphans_as` 调用一次；此时本进程还没有会话，保留期（默认 7 天）就是
//!   安全边界。**装配之后的热重载不再保证这个前提**：宿主若在同一进程里重建本插件，需要保证
//!   没有别的活跃会话，或先把保留期当作不可删除窗口。
//!
//! 会话退出期的清理**不走本层**：它只处理该会话登记的团队，是"收尾"而不是"孤儿判定"，由
//! `TeamCoordinator::reclaim_session_teams_as` 完成（先 `abort`/`dispose` 成员，再整目录删除；
//! 不看保留期、不要求成员空闲）。
//!
//! # 已知边界
//!
//! **`leader_session: None` 的团队会通过条件 2**（`None != Some(current_session)`）：旧档案或
//! 建队未完成的团队因此可能在保留期后被回收。这是有意的——没有 leader 记录的团队无法再确认
//! 归属，长期残留只会被误当成可用团队；更保守的编排应先用别的登记信息判定归属。

//!
//! # 单个失败不中断整场回收
//!
//! 每个团队独立处理：档案读不出来记一条 WARN 并保留，目录删不掉记一条 WARN 并继续下一支。只有
//! **扫描本身**失败（例如团队根目录不可读）才返回 [`AgentTeamError::Archive`]——那时没有
//! 任何团队可判定，继续也没有意义。
//!
//! # 删除顺序
//!
//! 删除只做一步：整目录删除 [`TeamPaths::remove_team_dir`]（裁决 53 的第四个 `std::fs` 允许点，
//! `remove_dir_all`，`NotFound` 视为已达成目标）。`team.json`、邮箱分片与其它残留一起消失，不
//! 先单独删档案——只删档案会让团队"半消失"，而回收的目标是目录本身。
//!
//! # 诊断不带路径
//!
//! 日志只记团队名、保留原因或稳定的错误类别（`io::ErrorKind`、[`AgentError::code`]）：本机绝对
//! 路径与上游自由文本都不得进入日志属性。

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::AgentError;
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{MemberStatus, TeamManifest};
use chrono::{DateTime, Duration, Utc};
use core_contracts::SessionId;
use subagent_contracts::BoxFuture;

use super::archive::{TeamArchive, TeamScanEntry};
use super::lock;
use super::types::TeamPaths;

/// 一条保留记录：哪支团队、因为哪一条被保留（日志与诊断用）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetainedTeam {
    /// 被保留的团队名。
    pub team_name: String,
    /// 保留原因；同一条团队只记最先命中的那一条（见模块文档的判定顺序）。
    pub reason: RetainReason,
}

/// 团队被保留的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetainReason {
    /// 档案损坏或读不出来：保留原件，绝不删除。
    Unreadable,
    /// 这支团队属于当前会话：本会话的团队由宿主清理收尾，不在这里删。
    CurrentSession,
    /// 名册上仍有非空闲成员，或运行时报告成员正忙。
    ActiveMember,
    /// 还在保留期内（创建时间太新）。
    WithinRetention,
}

/// 测试用的目录删除钩子：替换 [`TeamPaths::remove_team_dir`]，用来表达"某一支团队的删除失败"。
///
/// 生产构建里不存在这个类型（`#[cfg(test)]`）：真实删除只有一个入口，不需要为测试留抽象。
#[cfg(test)]
pub(crate) type DeleteHook = Arc<dyn Fn(&str) -> std::io::Result<()> + Send + Sync>;

/// 孤儿团队回收器：扫一遍团队根目录，删除同时满足四条条件的团队。
///
/// 本类型不缓存档案，也不监听变化：每次 [`OrphanSweeper::sweep`] 都重新扫描磁盘并重新问运行时，
/// 因此两次回收之间发生的变化不会被旧快照掩盖。
pub struct OrphanSweeper {
    /// 团队档案层：负责扫描根目录并区分"可解析"与"损坏"。
    archive: Arc<dyn TeamArchive>,
    /// 团队目录布局：删除整目录时用。
    paths: TeamPaths,
    /// 代理运行时：按成员的代理标识查询对外状态。
    runtime: Arc<AgentRuntimeService>,
    /// 保留期的天数；`0` 表示不做保留期门槛（见模块文档）。
    retention_days: u64,
    /// 最近一次回收的保留记录；每次 `sweep` 开头清空，供诊断读取。
    retained: Mutex<Vec<RetainedTeam>>,
    /// 测试钩子：替换目录删除（生产构建里没有这个字段）。
    #[cfg(test)]
    delete: Option<DeleteHook>,
}

impl OrphanSweeper {
    /// 用档案层、目录布局、运行时与保留期构造回收器。
    ///
    /// `retention_days` 来自装配（生产为配置项）：`0` 表示"不看创建时间"，非零表示"创建时间
    /// 早于 `now - retention_days` 才可回收"。
    pub fn new(
        archive: Arc<dyn TeamArchive>,
        paths: TeamPaths,
        runtime: Arc<AgentRuntimeService>,
        retention_days: u64,
    ) -> Self {
        Self {
            archive,
            paths,
            runtime,
            retention_days,
            retained: Mutex::new(Vec::new()),
            #[cfg(test)]
            delete: None,
        }
    }

    /// 最近一次回收的保留记录（按扫描顺序）。
    ///
    /// 每次 [`OrphanSweeper::sweep`] **一开始**就清空；扫描失败时不留下任何记录（旧记录也不会
    /// 被误读成这一次的结论），因此读到的永远是最近一次 sweep 的结论。它只服务诊断与用例：保留
    /// 原因不进入 `sweep` 的返回值（那里只有被删掉的团队名）。
    pub fn retained(&self) -> Vec<RetainedTeam> {
        lock(&self.retained).clone()
    }

    /// 扫一遍团队根目录，删除四条条件同时成立的团队，返回被删除的团队名（按字典序）。
    ///
    /// `current_session` 是发起回收的会话：它名下的团队即使满足其它条件也会保留。
    ///
    /// # 错误
    ///
    /// 只有扫描整场失败（团队根目录不可读、`list_dir` 报错）才返回
    /// [`AgentTeamError::Archive`]；单支团队的删除失败只记 WARN，不中断其余团队。
    pub fn sweep<'a>(
        &'a self,
        current_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentTeamError>> {
        self.sweep_inner(Some(current_session))
    }

    /// 不排除任何会话地扫一遍团队根目录，删除四条条件同时成立的团队。
    ///
    /// 这是插件装配时"下次启动"那次回收的入口：此时本进程还没有会话，没有"当前会话"可以排除。
    /// 判据与 [`OrphanSweeper::sweep`] 相同，只是第 2 条（不属于当前会话）不生效；保留期因此是
    /// 唯一的时间边界（见模块文档的"两个入口与调用时机"）。
    ///
    /// # 错误
    ///
    /// 与 [`OrphanSweeper::sweep`] 相同。
    pub fn sweep_all(&self) -> BoxFuture<'_, Result<Vec<String>, AgentTeamError>> {
        self.sweep_inner(None)
    }

    /// 两个公开入口共用的扫描：`current_session` 为 `Some` 时排除该会话名下的团队。
    ///
    /// 每次扫描开始先清空保留记录；扫描失败时保留记录为空（不留上一次的结论）。
    fn sweep_inner<'a>(
        &'a self,
        current_session: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<String>, AgentTeamError>> {
        Box::pin(async move {
            // 先清空上一次的记录：本次 scan 失败时也不能把旧结论当成这一次的。
            lock(&self.retained).clear();
            let entries = self.archive.scan().await?;
            let now = Utc::now();
            let mut deleted = Vec::new();
            let mut retained = Vec::new();
            for entry in entries {
                let Some(reason) = self.retention_reason(&entry, current_session, now) else {
                    if self.remove(&entry.team_name) {
                        deleted.push(entry.team_name);
                    }
                    continue;
                };
                agent_telemetry::event!(Info, "an orphan team candidate was retained");
                tracing::info!(
                    target: crate::LOG_TARGET,
                    team_name = %entry.team_name,
                    reason = ?reason,
                    "an orphan team candidate was retained"
                );
                retained.push(RetainedTeam {
                    team_name: entry.team_name,
                    reason,
                });
            }
            *lock(&self.retained) = retained;
            deleted.sort();
            Ok(deleted)
        })
    }

    /// 判定一支团队是否保留；`None` 表示四条条件都成立、可以删除。
    ///
    /// 名字按返回值读：`Some(reason)` 是保留原因，`None` 是"没有保留原因 ⇒ 可删"。顺序即优先级
    /// （见模块文档）：损坏 → 当前会话 → 活跃成员 → 保留期。`current_session` 为 `None` 时第 2 条
    /// 不生效（装配期全量扫描）。
    fn retention_reason(
        &self,
        entry: &TeamScanEntry,
        current_session: Option<&SessionId>,
        now: DateTime<Utc>,
    ) -> Option<RetainReason> {
        let Some(manifest) = entry.manifest.as_ref() else {
            return Some(RetainReason::Unreadable);
        };
        if current_session.is_some_and(|current| manifest.leader_session.as_ref() == Some(current))
        {
            return Some(RetainReason::CurrentSession);
        }
        if self.has_active_member(manifest) {
            return Some(RetainReason::ActiveMember);
        }
        if self.within_retention(manifest, now) {
            return Some(RetainReason::WithinRetention);
        }
        None
    }

    /// 名册里是否还有活跃成员：档案状态不是 `Idle`，或运行时对外状态不是 `Idle`。
    ///
    /// 运行时判据按"**必须**是 `Idle` 才算空闲"：`Busy` 与 [`VisibilityStatus::RequiresAction`]
    /// 都是活跃——后者在等用户答复或审批，不是闲着。这比裁决 R1 的字面"不是 `Busy`"更保守：
    /// 字面规则会把等待答复误判成空闲，从而删掉一个正在交互的团队（见模块文档）。
    ///
    /// 运行时读失败的处置见模块文档：`NotFound`/`Disposed`（实例已经不在）不算活跃，其余失败
    /// 按活跃处理，并记一条只带稳定错误码的 WARN。
    fn has_active_member(&self, manifest: &TeamManifest) -> bool {
        manifest.members.iter().any(|member| {
            if member.status != MemberStatus::Idle {
                return true;
            }
            // 契约保证成员的代理标识就是成员会话标识（`Member::member_agent_id` 的文档），
            // 而运行时的 `status` 按会话定位实例，因此这里换一次类型、不改值。
            let session = SessionId::from(member.member_agent_id.as_str());
            match self.runtime.api.status(&session) {
                Ok(snapshot) => snapshot.agent_state.status != VisibilityStatus::Idle,
                Err(AgentError::NotFound | AgentError::Disposed) => false,
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "an orphan team was retained because a member status could not be read",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        team_name = %manifest.name,
                        member_name = %member.name,
                        code = error.code(),
                        "an orphan team was retained because a member status could not be read"
                    );
                    true
                }
            }
        })
    }

    /// 是否还在保留期内；`retention_days == 0` 表示没有保留期门槛。
    ///
    /// 用"创建时间 + 保留期 <= 现在"而不是"现在 - 保留期 > 创建时间"。保留期本身先经
    /// [`Duration::try_days`] 归一：天数超出 [`chrono::TimeDelta`] 能表示的范围（或 `u64` 超出
    /// `i64`）时 `try_days` 返回 `None`——`TimeDelta::days` 在同样的输入上会 **panic**，所以不能
    /// 用它。`None` 与时间加法溢出一样按"永不到期"保留，避免一次极端配置把未来时间的团队当成
    /// 过期。
    fn within_retention(&self, manifest: &TeamManifest, now: DateTime<Utc>) -> bool {
        if self.retention_days == 0 {
            return false;
        }
        let window = i64::try_from(self.retention_days)
            .ok()
            .and_then(Duration::try_days);
        let Some(window) = window else {
            // 保留期无法用 `chrono` 表达：等价于"永远不到期"。
            return true;
        };
        match manifest.created_at.checked_add_signed(window) {
            Some(deadline) => deadline > now,
            None => true,
        }
    }

    /// 删除一支团队的目录；失败记一条不带路径的 WARN 并返回 `false`。
    ///
    /// 测试构建里可以换成钩子（[`DeleteHook`]），生产构建里只有一个真实入口。
    fn remove(&self, team_name: &str) -> bool {
        #[cfg(test)]
        if let Some(hook) = self.delete.as_ref() {
            return match hook(team_name) {
                Ok(()) => true,
                Err(error) => {
                    warn_delete_failed(team_name, &error);
                    false
                }
            };
        }
        match self.paths.remove_team_dir(team_name) {
            Ok(()) => true,
            Err(error) => {
                warn_delete_failed(team_name, &error);
                false
            }
        }
    }
}

#[cfg(test)]
impl OrphanSweeper {
    /// 用替换目录删除的钩子构造回收器（仅测试）。
    ///
    /// 真实删除只有一个入口（`std::fs::remove_dir_all`），没有可脚本化的失败点；需要表达"某支
    /// 团队删不掉"的用例从这里注入。
    pub(crate) fn with_delete_hook(mut self, hook: DeleteHook) -> Self {
        self.delete = Some(hook);
        self
    }
}

/// 记录一次"团队目录删不掉"的诊断：只带团队名与 `io::ErrorKind`，不带路径。
fn warn_delete_failed(team_name: &str, error: &std::io::Error) {
    agent_telemetry::event!(Warn, "an orphan team directory could not be removed");
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name,
        kind = ?error.kind(),
        "an orphan team directory could not be removed"
    );
}

#[cfg(test)]
#[path = "../../tests/unit/team/recovery/tests.rs"]
mod tests;
