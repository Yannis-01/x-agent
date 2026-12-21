//! 孤儿回收的四条件真值表、损坏档案的保护、单团队删除失败与保留期为 0 的语义。
//!
//! 用例走真实的目录删除（临时目录上的真实 `remove_dir_all`），只把**档案扫描**与**运行时状态**
//! 换成替身：前者让"损坏的档案"可表达，后者让每个成员的状态可脚本化。入口见
//! `src/team/recovery.rs` 里的 `#[cfg(test)] #[path]`；真实档案层上的同一行为见
//! `tests/team_recovery.rs`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_runtime_contracts::execution_and_scheduling::{
    AbortReceipt, AgentSnapshot, AgentState, AgentStatus, LoopStatus, RunAgentReceipt,
    RunAgentRequest, RuntimeLifecycle, ShutdownMode, SubmissionId, SubmissionReport,
    VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use agent_team_contracts::team::{Member, TeamBackend};
use chrono::{DateTime, Duration};
use core_contracts::AgentId;
use tempfile::TempDir;

use super::*;

/// 用例里的回收保留期（天）。
const RETENTION_DAYS: u64 = 7;
/// 发起回收的会话。
const CURRENT: &str = "current-session";
/// 不属于当前会话的 leader 会话。
const OTHER_LEADER: &str = "other-leader-session";

/// 只回答扫描结果的档案层替身：本模块的用例只走 `scan`，其余入口一律炸在调用点。
struct FakeArchive {
    /// 扫描结果，按调用方给的顺序返回。
    entries: Vec<TeamScanEntry>,
    /// 为真时 `scan` 返回 [`AgentTeamError::Archive`]：模拟"团队根目录读不出来"。
    fail_scan: Arc<AtomicBool>,
}

impl FakeArchive {
    /// 用一份扫描结果构造替身。
    fn new(entries: Vec<TeamScanEntry>) -> Self {
        Self {
            entries,
            fail_scan: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 一个可以在移动替身之后翻转的"扫描失败"开关。
    fn fail_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.fail_scan)
    }
}

impl TeamArchive for FakeArchive {
    fn load<'a>(
        &'a self,
        _team_name: &'a str,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>> {
        unreachable!("the orphan sweep never loads a single archive")
    }

    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamManifest>, AgentTeamError>> {
        unreachable!("the orphan sweep scans the root instead of listing parsed archives")
    }

    fn save<'a>(
        &'a self,
        _manifest: TeamManifest,
        _expected_revision: u64,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>> {
        unreachable!("the orphan sweep never writes an archive")
    }

    fn delete<'a>(&'a self, _team_name: &'a str) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        unreachable!("the orphan sweep removes the whole team directory instead")
    }

    fn scan<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamScanEntry>, AgentTeamError>> {
        let entries = self.entries.clone();
        let fail = self.fail_scan.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                return Err(AgentTeamError::Archive {
                    detail: "the team root could not be listed".to_owned(),
                });
            }
            Ok(entries)
        })
    }
}

/// 按会话回答对外状态的运行时替身：没脚本化的会话按"实例不在"（`NotFound`）回答。
#[derive(Default)]
struct FakeRuntime {
    /// 会话标识到对外状态的脚本。
    statuses: HashMap<String, VisibilityStatus>,
    /// 会话标识到读取失败的脚本；优先于 `statuses`。
    failures: HashMap<String, AgentError>,
}

impl FakeRuntime {
    /// 空的脚本：所有会话都按 `NotFound` 回答。
    fn new() -> Self {
        Self::default()
    }

    /// 脚本化一个会话的对外状态。
    fn with_status(mut self, session: &str, status: VisibilityStatus) -> Self {
        self.statuses.insert(session.to_owned(), status);
        self
    }

    /// 脚本化一个会话的读取失败。
    fn with_failure(mut self, session: &str, error: AgentError) -> Self {
        self.failures.insert(session.to_owned(), error);
        self
    }
}

impl AgentRuntimeApi for FakeRuntime {
    fn run_agent<'a>(
        &'a self,
        _request: RunAgentRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        unreachable!("the orphan sweep never submits a run")
    }

    fn wait_submission<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _submission_id: &'a SubmissionId,
    ) -> futures_util::future::BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        unreachable!("the orphan sweep never waits for a submission")
    }

    fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        if let Some(error) = self.failures.get(session_id.as_str()) {
            return Err(*error);
        }
        let status = self
            .statuses
            .get(session_id.as_str())
            .copied()
            .ok_or(AgentError::NotFound)?;
        Ok(AgentSnapshot {
            identity: Default::default(),
            agent_state: AgentState {
                status,
                loop_status: LoopStatus::Idle,
                agent_status: AgentStatus::Idle,
            },
            interactive: true,
        })
    }

    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        unreachable!("the orphan sweep never lists agent instances")
    }

    fn abort<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        unreachable!("the orphan sweep never aborts a run")
    }

    fn dispose<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<(), AgentError>> {
        unreachable!("the orphan sweep never disposes an instance")
    }

    fn shutdown<'a>(
        &'a self,
        _mode: ShutdownMode,
    ) -> futures_util::future::BoxFuture<'a, Result<(), AgentError>> {
        unreachable!("the orphan sweep never shuts the runtime down")
    }

    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
}

/// 带给定档案替身的回收器；`root` 是真实临时目录下的团队根目录。
fn sweeper_from(
    root: &Path,
    retention_days: u64,
    runtime: FakeRuntime,
    archive: FakeArchive,
) -> OrphanSweeper {
    OrphanSweeper::new(
        Arc::new(archive),
        TeamPaths::new(root.to_path_buf()),
        Arc::new(AgentRuntimeService {
            api: Box::new(runtime),
        }),
        retention_days,
    )
}

/// 带给定扫描结果的回收器。
fn sweeper_with(
    root: &Path,
    retention_days: u64,
    runtime: FakeRuntime,
    entries: Vec<TeamScanEntry>,
) -> OrphanSweeper {
    sweeper_from(root, retention_days, runtime, FakeArchive::new(entries))
}

/// 一个团队目录（真实建出来），返回它的路径。
fn seed_team(root: &Path, team_name: &str) -> PathBuf {
    let dir = root.join(team_name);
    std::fs::create_dir_all(&dir).expect("the temporary directory accepts a team directory");
    std::fs::write(dir.join("team.json"), "{}").expect("the temporary directory accepts a marker");
    dir
}

/// 一份档案：创建时间、leader 会话与成员表由入参决定。
fn manifest(
    team_name: &str,
    created_at: DateTime<Utc>,
    leader_session: Option<&str>,
    members: Vec<Member>,
) -> TeamManifest {
    TeamManifest {
        team_id: format!("team-id-{team_name}"),
        name: team_name.to_owned(),
        description: None,
        created_at,
        updated_at: created_at,
        leader_id: AgentId::from("leader-agent"),
        leader_session: leader_session.map(SessionId::from),
        allowed_paths: Vec::new(),
        hidden_terminal_pages: Vec::new(),
        teammate_default_model: None,
        teammate_backend: agent_team_contracts::team::TeamBackend::InProcess,
        revision: 1,
        members,
    }
}

/// 一个档案里的成员：代理标识等于名字（用例按它脚本运行时状态）。
fn member(name: &str, status: MemberStatus) -> Member {
    let stamp = Utc::now();
    Member {
        member_id: format!("member-id-{name}"),
        name: name.to_owned(),
        member_agent_id: AgentId::from(name),
        agent_type: None,
        backend: TeamBackend::InProcess,
        cwd: PathBuf::from("/work"),
        initial_task: None,
        model: None,
        color: None,
        force_plan: false,
        status,
        permission_mode: None,
        joined_at: stamp,
        updated_at: stamp,
        task_id: None,
        pre_plan_mode: None,
    }
}

/// 一个可解析、且（就本用例关心的字段而言）可删除的扫描项：30 天前创建、leader 不是当前会话、
/// 成员只有空闲的。
fn deletable(team_name: &str) -> TeamScanEntry {
    TeamScanEntry {
        team_name: team_name.to_owned(),
        manifest: Some(manifest(
            team_name,
            Utc::now() - Duration::days(30),
            Some(OTHER_LEADER),
            vec![member("explorer", MemberStatus::Idle)],
        )),
    }
}

/// 按团队名取出保留原因。
fn reason_of(retained: &[RetainedTeam], team_name: &str) -> Option<RetainReason> {
    retained
        .iter()
        .find(|entry| entry.team_name == team_name)
        .map(|entry| entry.reason)
}

#[tokio::test]
async fn only_teams_meeting_all_four_conditions_are_removed() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");

    // 基线：四条都成立 → 可删。
    let deletable_dir = seed_team(&root, "deletable");
    // 条件 2 单独不成立：属于当前会话。
    let current_dir = seed_team(&root, "current");
    // 条件 3 单独不成立（档案状态非空闲）。
    let roster_dir = seed_team(&root, "roster-active");
    // 条件 3 单独不成立（运行时报告忙）。
    let busy_dir = seed_team(&root, "runtime-busy");
    // 条件 3 单独不成立（运行时在等用户答复）：判据是"不是 `Busy`"，`RequiresAction` 同样活跃。
    let action_dir = seed_team(&root, "runtime-requires-action");
    // 条件 4 单独不成立：刚建出来。
    let fresh_dir = seed_team(&root, "fresh");
    // 条件 1 单独不成立：档案不可解析。
    let broken_dir = seed_team(&root, "broken");

    let entries = vec![
        deletable("deletable"),
        TeamScanEntry {
            team_name: "current".to_owned(),
            manifest: Some(manifest(
                "current",
                Utc::now() - Duration::days(30),
                Some(CURRENT),
                vec![member("idle-current", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "roster-active".to_owned(),
            manifest: Some(manifest(
                "roster-active",
                Utc::now() - Duration::days(30),
                Some(OTHER_LEADER),
                vec![member("running-member", MemberStatus::Running)],
            )),
        },
        TeamScanEntry {
            team_name: "runtime-busy".to_owned(),
            manifest: Some(manifest(
                "runtime-busy",
                Utc::now() - Duration::days(30),
                Some(OTHER_LEADER),
                vec![member("busy-member", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "runtime-requires-action".to_owned(),
            manifest: Some(manifest(
                "runtime-requires-action",
                Utc::now() - Duration::days(30),
                Some(OTHER_LEADER),
                vec![member("waiting-member", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "fresh".to_owned(),
            manifest: Some(manifest(
                "fresh",
                Utc::now(),
                Some(OTHER_LEADER),
                vec![member("fresh-idle", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "broken".to_owned(),
            manifest: None,
        },
    ];
    let runtime = FakeRuntime::new()
        .with_status("busy-member", VisibilityStatus::Busy)
        .with_status("waiting-member", VisibilityStatus::RequiresAction);
    let sweeper = sweeper_with(&root, RETENTION_DAYS, runtime, entries);

    let deleted = sweeper
        .sweep(&SessionId::from(CURRENT))
        .await
        .expect("the sweep reads the fake scan");

    assert_eq!(
        deleted,
        vec!["deletable".to_owned()],
        "only the baseline is removed"
    );
    assert!(
        !deletable_dir.exists(),
        "the removed team directory is gone"
    );

    let retained = sweeper.retained();
    assert_eq!(
        reason_of(&retained, "current"),
        Some(RetainReason::CurrentSession),
        "a team owned by the current session is retained"
    );
    assert_eq!(
        reason_of(&retained, "roster-active"),
        Some(RetainReason::ActiveMember),
        "a non-idle roster status keeps the team"
    );
    assert_eq!(
        reason_of(&retained, "runtime-busy"),
        Some(RetainReason::ActiveMember),
        "a busy runtime instance keeps the team"
    );
    assert_eq!(
        reason_of(&retained, "runtime-requires-action"),
        Some(RetainReason::ActiveMember),
        "waiting for an answer counts as active too: the rule is `not Busy`"
    );
    assert_eq!(
        reason_of(&retained, "fresh"),
        Some(RetainReason::WithinRetention),
        "a team inside the retention window is retained"
    );
    assert_eq!(
        reason_of(&retained, "broken"),
        Some(RetainReason::Unreadable),
        "an unreadable archive is retained, never deleted"
    );
    assert_eq!(retained.len(), 6, "every retained team is reported once");

    for dir in [
        current_dir,
        roster_dir,
        busy_dir,
        action_dir,
        fresh_dir,
        broken_dir,
    ] {
        assert!(
            dir.exists(),
            "a retained team directory is untouched: {dir:?}"
        );
    }
}

#[tokio::test]
async fn a_corrupt_archive_is_retained_and_its_bytes_are_untouched() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    let team_dir = seed_team(&root, "broken");
    let manifest_path = team_dir.join("team.json");
    std::fs::write(&manifest_path, "{not json").expect("the temporary directory accepts the bytes");
    let before = std::fs::read_to_string(&manifest_path).expect("the manifest exists");

    let entries = vec![TeamScanEntry {
        team_name: "broken".to_owned(),
        manifest: None,
    }];
    let sweeper = sweeper_with(&root, RETENTION_DAYS, FakeRuntime::new(), entries);

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert!(deleted.is_empty(), "an unreadable archive is never removed");
    assert_eq!(
        reason_of(&sweeper.retained(), "broken"),
        Some(RetainReason::Unreadable)
    );
    assert_eq!(
        std::fs::read_to_string(&manifest_path).expect("the manifest still exists"),
        before,
        "the corrupt archive is left byte-for-byte intact"
    );
}

#[tokio::test]
async fn one_failing_team_does_not_block_the_others() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    // 失败的团队排在最前面：如果实现"遇到失败就 break/return"，排在它后面的团队就不会被删，
    // 断言因此能抓住这一类回归（把失败放在最后时，提前退出与继续处理的结果完全一样）。
    let failing = seed_team(&root, "alpha-fails");
    let second = seed_team(&root, "beta");
    let third = seed_team(&root, "gamma");

    let entries = vec![
        deletable("alpha-fails"),
        deletable("beta"),
        deletable("gamma"),
    ];
    let hook_root = root.clone();
    let sweeper = sweeper_with(&root, RETENTION_DAYS, FakeRuntime::new(), entries)
        .with_delete_hook(Arc::new(move |team_name: &str| {
            if team_name == "alpha-fails" {
                return Err(std::io::Error::other("the directory is in use"));
            }
            std::fs::remove_dir_all(hook_root.join(team_name))
        }));

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert_eq!(
        deleted,
        vec!["beta".to_owned(), "gamma".to_owned()],
        "every team after the failure is still swept"
    );
    assert!(!second.exists(), "the second deletable team is removed");
    assert!(!third.exists(), "the third deletable team is removed");
    assert!(failing.exists(), "the failing team keeps its directory");
    assert!(
        !sweeper
            .retained()
            .iter()
            .any(|entry| entry.team_name == "alpha-fails"),
        "a deletion failure is not a retention reason"
    );
}

#[tokio::test]
async fn a_zero_retention_window_ignores_age_but_still_needs_the_other_three() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    let fresh_dir = seed_team(&root, "fresh");
    let active_dir = seed_team(&root, "active");

    let entries = vec![
        TeamScanEntry {
            team_name: "fresh".to_owned(),
            manifest: Some(manifest(
                "fresh",
                Utc::now(),
                Some(OTHER_LEADER),
                vec![member("fresh-idle", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "active".to_owned(),
            manifest: Some(manifest(
                "active",
                Utc::now(),
                Some(OTHER_LEADER),
                vec![member("running-member", MemberStatus::Running)],
            )),
        },
    ];
    let sweeper = sweeper_with(&root, 0, FakeRuntime::new(), entries);

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert_eq!(
        deleted,
        vec!["fresh".to_owned()],
        "a zero retention window deletes regardless of age"
    );
    assert!(!fresh_dir.exists(), "the fresh team is removed");
    assert_eq!(
        reason_of(&sweeper.retained(), "active"),
        Some(RetainReason::ActiveMember),
        "the active-member condition still applies with a zero retention window"
    );
    assert!(active_dir.exists(), "the active team is untouched");
}

#[tokio::test]
async fn a_runtime_read_failure_keeps_the_team() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    let team_dir = seed_team(&root, "unreadable-runtime");

    let runtime = FakeRuntime::new().with_failure("explorer", AgentError::WorkerFaulted);
    let sweeper = sweeper_with(
        &root,
        RETENTION_DAYS,
        runtime,
        vec![deletable("unreadable-runtime")],
    );

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert!(
        deleted.is_empty(),
        "an unreadable member status is not a deletion"
    );
    assert_eq!(
        reason_of(&sweeper.retained(), "unreadable-runtime"),
        Some(RetainReason::ActiveMember),
        "an unreadable runtime status is treated as active (fail closed)"
    );
    assert!(team_dir.exists());
}

#[tokio::test]
async fn a_removed_instance_counts_as_idle() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    let team_dir = seed_team(&root, "no-instance");

    let runtime = FakeRuntime::new().with_failure("explorer", AgentError::NotFound);
    let sweeper = sweeper_with(
        &root,
        RETENTION_DAYS,
        runtime,
        vec![deletable("no-instance")],
    );

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert_eq!(
        deleted,
        vec!["no-instance".to_owned()],
        "a member whose instance is gone does not keep the team alive"
    );
    assert!(!team_dir.exists());
}

#[tokio::test]
async fn a_disposed_instance_counts_as_idle() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    let team_dir = seed_team(&root, "disposed-instance");

    let runtime = FakeRuntime::new().with_failure("explorer", AgentError::Disposed);
    let sweeper = sweeper_with(
        &root,
        RETENTION_DAYS,
        runtime,
        vec![deletable("disposed-instance")],
    );

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert_eq!(
        deleted,
        vec!["disposed-instance".to_owned()],
        "a disposed instance is not an active member"
    );
    assert!(!team_dir.exists());
}

#[tokio::test]
async fn retention_reasons_follow_the_documented_priority() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    let owned_dir = seed_team(&root, "owned-fresh");
    let busy_dir = seed_team(&root, "busy-fresh");

    // 同时违反条件 2 与条件 4：报告先判定的"当前会话"。
    // 同时违反条件 3 与条件 4：报告先判定的"活跃成员"。
    let entries = vec![
        TeamScanEntry {
            team_name: "owned-fresh".to_owned(),
            manifest: Some(manifest(
                "owned-fresh",
                Utc::now(),
                Some(CURRENT),
                vec![member("owned-idle", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "busy-fresh".to_owned(),
            manifest: Some(manifest(
                "busy-fresh",
                Utc::now(),
                Some(OTHER_LEADER),
                vec![member("busy-fresh-member", MemberStatus::Idle)],
            )),
        },
    ];
    let runtime =
        FakeRuntime::new().with_status("busy-fresh-member", VisibilityStatus::RequiresAction);
    let sweeper = sweeper_with(&root, RETENTION_DAYS, runtime, entries);

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert!(deleted.is_empty(), "both teams are retained");
    let retained = sweeper.retained();
    assert_eq!(
        reason_of(&retained, "owned-fresh"),
        Some(RetainReason::CurrentSession),
        "the current-session condition is reported before the retention window"
    );
    assert_eq!(
        reason_of(&retained, "busy-fresh"),
        Some(RetainReason::ActiveMember),
        "the active-member condition is reported before the retention window"
    );
    assert!(owned_dir.exists() && busy_dir.exists());
}

#[tokio::test]
async fn a_failed_scan_leaves_no_stale_retention_records() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    seed_team(&root, "fresh");

    let entries = vec![TeamScanEntry {
        team_name: "fresh".to_owned(),
        manifest: Some(manifest(
            "fresh",
            Utc::now(),
            Some(OTHER_LEADER),
            vec![member("fresh-idle", MemberStatus::Idle)],
        )),
    }];
    let archive = FakeArchive::new(entries);
    let fail = archive.fail_handle();
    let sweeper = sweeper_from(&root, RETENTION_DAYS, FakeRuntime::new(), archive);

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();
    assert!(deleted.is_empty());
    assert_eq!(
        sweeper.retained().len(),
        1,
        "the first sweep records one team"
    );

    fail.store(true, Ordering::SeqCst);
    let error = sweeper
        .sweep(&SessionId::from(CURRENT))
        .await
        .expect_err("a failing scan is reported");
    assert!(matches!(error, AgentTeamError::Archive { .. }));
    assert!(
        sweeper.retained().is_empty(),
        "a failed scan must not leave the previous sweep's records readable"
    );
}

#[tokio::test]
async fn an_empty_scan_removes_nothing() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    std::fs::create_dir_all(&root).expect("the temporary directory accepts the root");
    let sweeper = sweeper_with(&root, RETENTION_DAYS, FakeRuntime::new(), Vec::new());

    let deleted = sweeper.sweep(&SessionId::from(CURRENT)).await.unwrap();

    assert!(deleted.is_empty());
    assert!(sweeper.retained().is_empty());
}

#[tokio::test]
async fn sweep_all_ignores_the_current_session_but_keeps_the_other_conditions() {
    let directory = TempDir::new().expect("a temporary directory is available");
    let root = directory.path().join("teams");
    // 装配期扫描：本进程还没有会话，因此"属于某个会话"不再构成保留理由。另外两条仍然生效：
    // 活跃成员与保留期。
    let owned_dir = seed_team(&root, "owned-old");
    let active_dir = seed_team(&root, "active-old");
    let fresh_dir = seed_team(&root, "owned-fresh");

    let entries = vec![
        TeamScanEntry {
            team_name: "owned-old".to_owned(),
            manifest: Some(manifest(
                "owned-old",
                Utc::now() - Duration::days(30),
                Some(CURRENT),
                vec![member("owned-idle", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "active-old".to_owned(),
            manifest: Some(manifest(
                "active-old",
                Utc::now() - Duration::days(30),
                Some(OTHER_LEADER),
                vec![member("still-running", MemberStatus::Idle)],
            )),
        },
        TeamScanEntry {
            team_name: "owned-fresh".to_owned(),
            manifest: Some(manifest(
                "owned-fresh",
                Utc::now(),
                Some(CURRENT),
                vec![member("fresh-idle", MemberStatus::Idle)],
            )),
        },
    ];
    let runtime = FakeRuntime::new().with_status("still-running", VisibilityStatus::Busy);
    let sweeper = sweeper_with(&root, RETENTION_DAYS, runtime, entries);

    let deleted = sweeper
        .sweep_all()
        .await
        .expect("the sweep reads the entries");

    assert_eq!(
        deleted,
        vec!["owned-old".to_owned()],
        "an old idle team of any session is reclaimed; active and fresh teams are not"
    );
    assert!(!owned_dir.exists(), "the old team directory is removed");
    assert!(active_dir.exists(), "a team with an active member stays");
    assert!(
        fresh_dir.exists(),
        "a team within the retention window stays"
    );
    assert_eq!(
        reason_of(&sweeper.retained(), "active-old"),
        Some(RetainReason::ActiveMember)
    );
    assert_eq!(
        reason_of(&sweeper.retained(), "owned-fresh"),
        Some(RetainReason::WithinRetention)
    );
    assert!(
        reason_of(&sweeper.retained(), "owned-old").is_none(),
        "the deleted team is not reported as retained"
    );
}
