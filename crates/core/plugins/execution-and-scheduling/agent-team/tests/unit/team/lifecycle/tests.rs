//! `write_member_status` 的"写入之后重读确认"循环：被吞掉的写入必须重试，三次都没确认必须报固定
//! 错误，成员不在册必须直接失败。
//!
//! 这些用例不需要真实目录：替身档案把"磁盘优先合并"这件事如实演出来（命中吞掉列表的写入会把调用
//! 方的成员表替换成磁盘上的旧表并照样返回 `Ok`），因此循环的行为可以被确定性地测到——这也是不依
//! 赖并发调度就能验证裁决 67 的 CAS 语义的原因。入口见 `src/team/lifecycle.rs` 里的
//! `#[cfg(test)]` + `#[path]`。端到端行为（两个成员并发结算、结算写汇报）在 `tests/team_members.rs`。

use std::path::PathBuf;
use std::sync::Mutex;

use agent_team_contracts::team::TeamBackend;

use super::*;

/// 内存档案替身：可以选择性吞掉第 n 次写入，模拟"磁盘优先合并"的丢写。
struct StubArchive {
    /// 当前"磁盘"状态。
    state: Mutex<TeamManifest>,
    /// 从 1 开始的写入序号；命中列表的写入会被吞掉（成员表换成磁盘上的旧成员表）。
    swallowed: Vec<usize>,
    /// `save` 的调用次数。
    saves: Mutex<usize>,
}

impl StubArchive {
    /// 不吞掉任何写入的替身。
    fn new(manifest: TeamManifest) -> Self {
        Self {
            state: Mutex::new(manifest),
            swallowed: Vec::new(),
            saves: Mutex::new(0),
        }
    }

    /// 吞掉指定写入序号（从 1 开始）的替身。
    fn losing(manifest: TeamManifest, swallowed: Vec<usize>) -> Self {
        Self {
            swallowed,
            ..Self::new(manifest)
        }
    }

    /// `save` 被调用的次数。
    fn saves(&self) -> usize {
        *self.saves.lock().unwrap()
    }

    /// 从"磁盘"上读一个成员；不存在时直接失败（用例的前提不成立）。
    fn member(&self, member_name: &str) -> Member {
        self.state
            .lock()
            .unwrap()
            .members
            .iter()
            .find(|member| member.name == member_name)
            .cloned()
            .expect("the stub roster holds the member")
    }
}

impl TeamArchive for StubArchive {
    /// 返回当前"磁盘"状态。
    fn load<'a>(
        &'a self,
        _team_name: &'a str,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>> {
        Box::pin(async move { Ok(self.state.lock().unwrap().clone()) })
    }

    /// 只有一份档案：列表就是它。
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamManifest>, AgentTeamError>> {
        Box::pin(async move { Ok(vec![self.state.lock().unwrap().clone()]) })
    }

    /// 写入一次；命中吞掉列表时按磁盘优先合并（调用方改的那一行被旧成员表覆盖），但照样返回 `Ok`
    /// ——这正是真实档案层在版本冲突时的行为，也是这里必须重读确认的理由。
    fn save<'a>(
        &'a self,
        mut manifest: TeamManifest,
        _expected_revision: u64,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentTeamError>> {
        Box::pin(async move {
            let mut state = self.state.lock().unwrap();
            let attempt = {
                let mut saves = self.saves.lock().unwrap();
                *saves += 1;
                *saves
            };
            // 与真实档案层一致：每次写入都把 revision 推进一格。
            manifest.revision = state.revision.saturating_add(1);
            if self.swallowed.contains(&attempt) {
                manifest.members = state.members.clone();
            }
            let stored = manifest.clone();
            *state = manifest;
            Ok(stored)
        })
    }

    /// 本文件不用删除。
    fn delete<'a>(&'a self, _team_name: &'a str) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(async move { Ok(()) })
    }
}

/// 一个成员行：状态 `running`，其余字段取固定值。
fn member(name: &str) -> Member {
    Member {
        member_id: format!("member-id-{name}"),
        name: name.to_owned(),
        member_agent_id: AgentId::from(format!("member-{name}")),
        agent_type: Some("teammate".to_owned()),
        backend: TeamBackend::InProcess,
        cwd: PathBuf::from("/work"),
        initial_task: None,
        model: None,
        color: None,
        force_plan: false,
        status: MemberStatus::Running,
        permission_mode: None,
        joined_at: Utc::now(),
        updated_at: Utc::now(),
        task_id: None,
        pre_plan_mode: None,
    }
}

/// 一份带两个成员的档案：并发写者会动 `reviewer`，被观察的是 `explorer`。
fn manifest() -> TeamManifest {
    TeamManifest {
        team_id: "team-id-refactor".to_owned(),
        name: "refactor".to_owned(),
        description: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        leader_id: AgentId::from("leader-agent"),
        leader_session: Some(SessionId::from("leader-session")),
        allowed_paths: Vec::new(),
        hidden_terminal_pages: Vec::new(),
        teammate_default_model: None,
        teammate_backend: agent_team_contracts::team::TeamBackend::InProcess,
        revision: 0,
        members: vec![member("explorer"), member("reviewer")],
    }
}

#[tokio::test]
async fn a_swallowed_write_is_retried_until_the_status_is_confirmed() {
    let archive = StubArchive::losing(manifest(), vec![1]);

    let (stored, target) = write_member_status(
        &archive,
        "refactor",
        "explorer",
        MemberStatus::Idle,
        Utc::now(),
    )
    .await
    .expect("the second attempt is confirmed");

    assert_eq!(
        target.status,
        MemberStatus::Idle,
        "the verified row is idle"
    );
    assert_eq!(stored.revision, 2, "the second write landed on the disk");
    assert_eq!(
        archive.member("explorer").status,
        MemberStatus::Idle,
        "the roster on disk is idle"
    );
    assert_eq!(
        archive.member("reviewer").status,
        MemberStatus::Running,
        "the other member is untouched"
    );
    assert_eq!(archive.saves(), 2, "exactly one retry was needed");
}

#[tokio::test]
async fn three_swallowed_writes_report_the_fixed_internal_error() {
    let archive = StubArchive::losing(manifest(), vec![1, 2, 3]);

    let error = write_member_status(
        &archive,
        "refactor",
        "explorer",
        MemberStatus::Idle,
        Utc::now(),
    )
    .await
    .expect_err("a roster that keeps changing cannot be confirmed");

    assert!(
        matches!(error, AgentTeamError::Internal { ref detail }
            if detail == ROSTER_CONCURRENT),
        "the exhausted loop reports the ruled sentence: {error:?}"
    );
    assert_eq!(archive.saves(), ROSTER_ATTEMPTS, "the loop is bounded");
    assert_eq!(
        archive.member("explorer").status,
        MemberStatus::Running,
        "no partial write is claimed as a success"
    );
}

#[tokio::test]
async fn a_member_that_is_not_on_the_roster_is_not_found() {
    let archive = StubArchive::new(manifest());

    let error = write_member_status(
        &archive,
        "refactor",
        "ghost",
        MemberStatus::Idle,
        Utc::now(),
    )
    .await
    .expect_err("an unknown member cannot be written");

    assert!(
        matches!(error, AgentTeamError::MemberNotFound { ref member_name, .. }
            if member_name == "ghost"),
        "{error:?}"
    );
    assert_eq!(
        archive.saves(),
        0,
        "nothing is written for an unknown member"
    );
}

#[tokio::test]
async fn a_status_that_is_already_the_target_is_still_written_once() {
    let mut manifest = manifest();
    manifest.members[0].status = MemberStatus::Idle;
    let archive = StubArchive::new(manifest);

    let (_, target) = write_member_status(
        &archive,
        "refactor",
        "explorer",
        MemberStatus::Idle,
        Utc::now(),
    )
    .await
    .expect("an already-idle member is confirmed immediately");

    assert_eq!(target.status, MemberStatus::Idle);
    assert_eq!(
        archive.saves(),
        1,
        "the helper does not short-circuit: the caller's updated_at is applied"
    );
}

#[tokio::test]
async fn the_helper_returns_the_verified_row_of_the_target_member() {
    let archive = StubArchive::new(manifest());

    let (_, target) = write_member_status(
        &archive,
        "refactor",
        "reviewer",
        MemberStatus::ShutdownRequested,
        Utc::now(),
    )
    .await
    .expect("the status transition is confirmed");

    assert_eq!(
        target.member_id, "member-id-reviewer",
        "the returned row belongs to the asked member, not to the first one"
    );
    assert_eq!(target.status, MemberStatus::ShutdownRequested);
}

#[test]
fn a_round_completion_maps_to_the_idle_reason() {
    assert_eq!(
        idle_reason(CompletionStatus::Completed),
        IdleReason::TurnFinished
    );
    assert_eq!(
        idle_reason(CompletionStatus::Stopped),
        IdleReason::Interrupted
    );
    assert_eq!(idle_reason(CompletionStatus::Failed), IdleReason::Failed);
}
