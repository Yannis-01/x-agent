//! `IdentityLayer` 的行为：指针反查、档案交叉校验、写入与删除、extras 交叉校验。
//!
//! 用例走真实的身份层，上游只换两个替身：文件末尾的 [`FakeMeta`]（会话元数据，只保存投影）与
//! [`StubArchive`]（只回答一份档案，其余方法被调用即说明身份层越界）。入口见
//! `src/team/identity.rs` 里的 `#[cfg(test)] #[path]`。
//!
//! 这里不复用 `tests/support/fake_services.rs` 的 `FakeSessionMeta`：同一个 `#[path]` 文件在本
//! crate 的 lib 测试里只能被引入一次（恢复层已经引用了它），而身份层只需要三个方法的行为。
//!
//! 每个用例只用一条会话、一支团队：身份层不持有状态，全部事实来自指针、档案与 extras，因此
//! "一份指针 + 一份档案"就足以覆盖它的每条分支。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::BoxFuture;
use agent_coordination_contracts::team::{Member, MembershipPointer, TeamManifest, TeamRole};
use chrono::{TimeZone, Utc};
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangedEntry, MetaError, MetaKey,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SessionMetaLifecycle,
    SetSessionMetaParams,
};
use context_management_contracts::transcript::transcript::MetadataEventSource;
use core_contracts::{AgentId, SessionId};

use super::*;

/// 用例唯一的成员会话；指针按它读写。
const MEMBER_SESSION: &str = "member-session";

/// 用例唯一的 leader 会话；档案的 `leader_session` 取它。
const LEADER_SESSION: &str = "leader-session";

/// 成员会话标识。
fn session() -> SessionId {
    SessionId::from(MEMBER_SESSION)
}

/// leader 会话标识。
fn leader_session() -> SessionId {
    SessionId::from(LEADER_SESSION)
}

/// 一份档案：一个成员（名字由参数给出），leader 会话固定。
fn manifest(team_id: &str, team_name: &str, member_name: &str) -> TeamManifest {
    let stamp = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    TeamManifest {
        team_id: team_id.to_owned(),
        name: team_name.to_owned(),
        description: None,
        created_at: stamp,
        updated_at: stamp,
        leader_id: AgentId::from("leader"),
        leader_session: Some(leader_session()),
        allowed_paths: Vec::new(),
        hidden_terminal_pages: Vec::new(),
        revision: 1,
        members: vec![member(member_name)],
    }
}

/// 一个成员：标识由名字派生，代理标识等于成员名（与真实档案的写法一致）。
fn member(name: &str) -> Member {
    let stamp = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    Member {
        member_id: format!("member-id-{name}"),
        name: name.to_owned(),
        member_agent_id: AgentId::from(name),
        agent_type: Some("teammate".to_owned()),
        backend: agent_coordination_contracts::team::TeamBackend::InProcess,
        cwd: std::path::PathBuf::from("/work"),
        initial_task: None,
        model: None,
        color: Some("blue".to_owned()),
        force_plan: false,
        status: agent_coordination_contracts::team::MemberStatus::Idle,
        permission_mode: None,
        joined_at: stamp,
        updated_at: stamp,
        task_id: None,
    }
}

/// 一份成员指针：六个字段与 `manifest` 的成员对得上。
fn membership_pointer() -> MembershipPointer {
    MembershipPointer {
        team_id: "team-id".to_owned(),
        team_name: "team".to_owned(),
        member_id: "member-id-explorer".to_owned(),
        member_name: "explorer".to_owned(),
        color: Some("blue".to_owned()),
        role: TeamRole::Member,
    }
}

/// 装配一份身份层：元数据替身 + 只回答一份档案的替身。
fn layer(meta: &FakeMeta, manifest: Option<TeamManifest>) -> IdentityLayer {
    layer_for(
        meta,
        StubArchive {
            manifest,
            corrupt: false,
        },
    )
}

/// 装配一份身份层，档案替身按给定脚本回答。
fn layer_for(meta: &FakeMeta, stub: StubArchive) -> IdentityLayer {
    let archive: Arc<dyn TeamArchive> = Arc::new(stub);
    IdentityLayer::new(meta.service(), archive)
}

/// 写一份指针：走被测的 `bind`，顺带覆盖"写成功"这条路径。
async fn bind_pointer(layer: &IdentityLayer, pointer: MembershipPointer) {
    layer
        .bind(&session(), pointer)
        .await
        .expect("the fake session metadata accepts the membership pointer");
}

/// 团队档案替身：只回答一份档案，其余端口方法被调用即说明身份层越界。
struct StubArchive {
    /// 要回答的档案；`None` 表示"磁盘上没有这支团队"。
    manifest: Option<TeamManifest>,
    /// 为真时按 `ArchiveCorrupt` 报出：模拟磁盘上的档案解析不出来。
    corrupt: bool,
}

impl TeamArchive for StubArchive {
    /// 按团队名回答固定档案；名字不符按 `TeamNotFound`、`corrupt` 置位时按 `ArchiveCorrupt` 报出。
    ///
    /// 先断言团队名是单段路径名：真实档案层会把它拼进路径（`TeamPaths` 只有 `debug_assert!`），
    /// 因此身份层必须在调用本层之前完成校验——校验漏了，这里的断言会先炸，而不是用例被
    /// "碰巧不 panic"放过。
    fn load<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentCoordinationError>> {
        Box::pin(async move {
            assert!(
                is_single_segment(team_name),
                "the identity layer must validate the team name before loading the archive"
            );
            if self.corrupt {
                return Err(AgentCoordinationError::ArchiveCorrupt {
                    team_name: team_name.to_owned(),
                });
            }
            match &self.manifest {
                Some(manifest) if manifest.name == team_name => Ok(manifest.clone()),
                _ => Err(AgentCoordinationError::TeamNotFound {
                    team_name: team_name.to_owned(),
                }),
            }
        })
    }

    /// 身份层不列档案。
    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamManifest>, AgentCoordinationError>> {
        unreachable!("the identity layer never lists team archives")
    }

    /// 身份层不写档案。
    fn save<'a>(
        &'a self,
        _manifest: TeamManifest,
        _expected_revision: u64,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentCoordinationError>> {
        unreachable!("the identity layer never saves a team archive")
    }

    /// 身份层不删档案。
    fn delete<'a>(
        &'a self,
        _team_name: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        unreachable!("the identity layer never deletes a team archive")
    }
}

/// 会话元数据替身：会话标识 →（`(plugin_name, name)` → 值），并允许脚本化"会话已关闭"与
/// "读/删失败"。
///
/// 只保存投影，不模拟 transcript 事件：身份层关心的是"指针写在哪个键上、值是不是六键形状、
/// 会话关闭时写入会不会被拒、上游读/删失败怎么翻译"，这四件事都不需要事件日志。
#[derive(Clone, Default)]
struct FakeMeta {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<MetaState>,
}

/// 替身的共享状态。
#[derive(Default)]
struct MetaState {
    /// 每会话的元数据投影。
    metas: Mutex<HashMap<SessionId, MetaSnapshot>>,
    /// 为真时写入一律返回 `NotActive`：模拟会话已关闭。
    not_active: AtomicBool,
    /// 为真时读取一律返回 `Persist`：模拟投影不可读。
    read_fails: AtomicBool,
    /// 为真时删除一律返回 `NotActive`：模拟删除时会话已经关闭。
    delete_fails: AtomicBool,
}

impl FakeMeta {
    /// 构造一个允许写入的替身。
    fn new() -> Self {
        Self::default()
    }

    /// 构造会话元数据服务句柄；`api` 与代次接口共用同一份状态。
    fn service(&self) -> Arc<SessionMetaService> {
        Arc::new(SessionMetaService {
            api: Box::new(self.clone()),
            lifecycle: Box::new(self.clone()),
        })
    }

    /// 脚本化：之后每次写入都返回 [`MetaError::NotActive`]。
    fn script_not_active(&self) {
        self.state.not_active.store(true, Ordering::SeqCst);
    }

    /// 脚本化：之后每次读取都返回 [`MetaError::Persist`]。
    fn script_read_failure(&self) {
        self.state.read_fails.store(true, Ordering::SeqCst);
    }

    /// 脚本化：之后每次删除都返回 [`MetaError::NotActive`]。
    fn script_delete_failure(&self) {
        self.state.delete_fails.store(true, Ordering::SeqCst);
    }

    /// 读一项元数据；用于断言写入方插件名、字段名与值。
    fn get(&self, session_id: &SessionId, plugin_name: &str, name: &str) -> Option<MetaValue> {
        let key: MetaKey = (plugin_name.to_owned(), name.to_owned());
        self.state
            .metas
            .lock()
            .unwrap()
            .get(session_id)
            .and_then(|metas| metas.get(&key))
            .cloned()
    }

    /// 返回一个会话里全部元数据键。
    fn keys(&self, session_id: &SessionId) -> Vec<MetaKey> {
        self.state
            .metas
            .lock()
            .unwrap()
            .get(session_id)
            .map(|metas| metas.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 在锁内读改写一个会话的投影，返回改动后的快照。
    fn with(&self, session_id: &SessionId, update: impl FnOnce(&mut MetaSnapshot)) -> MetaSnapshot {
        let mut metas = self.state.metas.lock().unwrap();
        let snapshot = metas.entry(session_id.clone()).or_default();
        update(snapshot);
        snapshot.clone()
    }
}

impl SessionMetaApi for FakeMeta {
    /// 写入一项元数据；被脚本化成"会话已关闭"时返回 `NotActive`。
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            if self.state.not_active.load(Ordering::SeqCst) {
                return Err(MetaError::NotActive {
                    session_id: params.session_id.to_string(),
                });
            }
            let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
            let snapshot = self.with(&params.session_id, |metas| {
                metas.insert(key, params.value.clone());
            });
            let revision = snapshot.len() as u64;
            Ok(MetaReceipt {
                session_id: params.session_id,
                transcript_revision: revision,
                metadata_projection_revision: revision,
                projection_version: META_PROJECTION_VERSION,
                changed_entries: vec![MetaChangedEntry {
                    plugin_name: params.plugin_name,
                    name: params.name,
                    value: Some(params.value),
                    source: MetadataEventSource::Set,
                    transcript_revision: revision,
                    metadata_projection_revision: revision,
                }],
                effective_snapshot: snapshot,
            })
        })
    }

    /// 读一项元数据；不存在返回 `None`，被脚本化成"投影不可读"时返回 `Persist`。
    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(async move {
            if self.state.read_fails.load(Ordering::SeqCst) {
                return Err(MetaError::Persist {
                    name: name.to_owned(),
                    reason: "the fake projection is unreadable".to_owned(),
                });
            }
            Ok(self.get(session_id, plugin_name, name))
        })
    }

    /// 读整个会话的元数据快照。
    fn get_session_metas<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        Box::pin(async move {
            Ok(self
                .state
                .metas
                .lock()
                .unwrap()
                .get(session_id)
                .cloned()
                .unwrap_or_default())
        })
    }

    /// 删除一项元数据；未命中同样返回回执，被脚本化成"会话已关闭"时返回 `NotActive`。
    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            if self.state.delete_fails.load(Ordering::SeqCst) {
                return Err(MetaError::NotActive {
                    session_id: params.session_id.to_string(),
                });
            }
            let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
            let snapshot = self.with(&params.session_id, |metas| {
                metas.remove(&key);
            });
            let revision = snapshot.len() as u64;
            Ok(MetaReceipt {
                session_id: params.session_id,
                transcript_revision: revision,
                metadata_projection_revision: revision,
                projection_version: META_PROJECTION_VERSION,
                changed_entries: vec![MetaChangedEntry {
                    plugin_name: params.plugin_name,
                    name: params.name,
                    value: None,
                    source: MetadataEventSource::Delete,
                    transcript_revision: revision,
                    metadata_projection_revision: revision,
                }],
                effective_snapshot: snapshot,
            })
        })
    }

    /// 删除一个会话的全部元数据。
    fn delete_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move {
            self.state.metas.lock().unwrap().remove(session_id);
            Ok(())
        })
    }
}

impl SessionMetaLifecycle for FakeMeta {
    /// 替身不做代次管理：恒返回同一个代次。
    fn session_opened(&self, _session_id: &SessionId) -> u64 {
        1
    }

    /// 替身没有关闭流程：返回当前代次。
    fn begin_closing(&self, _session_id: &SessionId) -> Option<u64> {
        Some(1)
    }

    /// 替身没有在途许可：收尾立即完成。
    fn finish_closing<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// 直接往元数据替身里写一个原始值，绕过 `bind`：用来构造"读得出来、解不开"的指针。
async fn write_raw(meta: &FakeMeta, value: serde_json::Value) {
    meta.set_session_meta(SetSessionMetaParams {
        session_id: session(),
        plugin_name: "codeagent.team".to_owned(),
        name: "membership".to_owned(),
        value,
        operation_id: None,
        expected_revision: None,
        expected_metadata_projection_revision: None,
    })
    .await
    .expect("the fake session metadata accepts a raw value");
}

#[tokio::test]
async fn a_session_without_a_pointer_has_no_identity() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));

    // 没有指针就没有身份：档案里"恰好有同名成员"不足以把一个会话认成成员。
    assert_eq!(
        layer.resolve(&session()).await.expect("reading is fine"),
        None
    );
}

#[tokio::test]
async fn a_pointer_resolves_to_the_archived_member() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
    bind_pointer(&layer, membership_pointer()).await;

    let identity = layer
        .resolve(&session())
        .await
        .expect("reading is fine")
        .expect("the pointer names a member of the archived team");

    // 身份 = 指针的冻结快照 + 档案反查出的代理标识：指针里没有代理标识字段。
    assert_eq!(identity.team_id, "team-id");
    assert_eq!(identity.team_name, "team");
    assert_eq!(identity.member_id, "member-id-explorer");
    assert_eq!(identity.member_name, "explorer");
    assert_eq!(identity.color.as_deref(), Some("blue"));
    assert_eq!(identity.role, TeamRole::Member);
    assert_eq!(identity.member_agent_id, AgentId::from("explorer"));
}

#[tokio::test]
async fn a_pointer_to_a_missing_member_reports_a_fixed_failure() {
    let meta = FakeMeta::new();
    // 档案里只有 `reviewer`，指针却指向 `explorer`：身份不可确证，因此不伪造。
    let layer = layer(&meta, Some(manifest("team-id", "team", "reviewer")));
    bind_pointer(&layer, membership_pointer()).await;

    let error = layer
        .resolve(&session())
        .await
        .expect_err("an unknown member cannot be resolved");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "membership points at an unknown team member".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_pointer_to_a_missing_team_reports_the_same_fixed_failure() {
    let meta = FakeMeta::new();
    // 团队整支不在磁盘上：与"成员不在册"同一条固定说明，不泄漏"团队名是否存在"。
    let layer = layer(&meta, None);
    bind_pointer(&layer, membership_pointer()).await;

    let error = layer
        .resolve(&session())
        .await
        .expect_err("a missing team cannot be resolved");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "membership points at an unknown team member".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_pointer_to_a_replaced_team_reports_the_same_fixed_failure() {
    let meta = FakeMeta::new();
    // 同名团队已被新团队替代（团队标识不同）：旧指针描述的那支团队不在了。
    let layer = layer(&meta, Some(manifest("another-team-id", "team", "explorer")));
    bind_pointer(&layer, membership_pointer()).await;

    let error = layer
        .resolve(&session())
        .await
        .expect_err("a stale team identifier cannot be resolved");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "membership points at an unknown team member".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_pointer_whose_team_name_is_not_a_path_segment_is_refused() {
    // 团队名会拼进档案路径，而 `TeamPaths` 只在路径构造函数里 `debug_assert!`：发布构建不会拒绝
    // `..` 与分隔符，读档案因此可能逃出团队根目录。身份层必须在碰档案之前拒绝，且不 panic。
    for team_name in ["", "../x", "a/b", "a\\b", "a:b"] {
        let meta = FakeMeta::new();
        let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
        let mut pointer = membership_pointer();
        pointer.team_name = team_name.to_owned();
        bind_pointer(&layer, pointer).await;

        let error = layer
            .resolve(&session())
            .await
            .expect_err("a pointer with an unsafe team name cannot be resolved");

        assert_eq!(
            error,
            AgentCoordinationError::Internal {
                detail: "membership points at an unknown team member".to_owned(),
            },
            "{team_name:?} must be refused with the fixed sentence"
        );
    }
}

#[tokio::test]
async fn a_corrupt_archive_reports_the_same_fixed_failure() {
    let meta = FakeMeta::new();
    let layer = layer_for(
        &meta,
        StubArchive {
            manifest: None,
            corrupt: true,
        },
    );
    bind_pointer(&layer, membership_pointer()).await;

    // 档案在、但解析不出来：成员同样不可确证，与"团队不在"共用一句固定说明。
    let error = layer
        .resolve(&session())
        .await
        .expect_err("a corrupt archive cannot confirm a member");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "membership points at an unknown team member".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_leader_pointer_resolves_through_the_archived_leader_session() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
    let mut pointer = membership_pointer();
    pointer.role = TeamRole::Leader;
    pointer.member_id = "leader".to_owned();
    pointer.member_name = "leader".to_owned();
    // leader 不是档案成员行，它由 leader 会话得到身份。
    layer
        .bind(&leader_session(), pointer)
        .await
        .expect("the fake session metadata accepts the pointer");

    let identity = layer
        .resolve(&leader_session())
        .await
        .expect("reading is fine")
        .expect("the leader session names the archived leader");

    assert_eq!(identity.role, TeamRole::Leader);
    assert_eq!(identity.member_name, "leader");
    // `member_agent_id` 是档案的 `leader_id`（leader 代理标识），不是 leader 会话标识：
    // 夹具刻意让两者不同，免得用例把"会话标识"当成"代理标识"。
    assert_eq!(identity.member_agent_id, AgentId::from("leader"));
    assert_ne!(identity.member_agent_id, AgentId::from(LEADER_SESSION));
}

#[tokio::test]
async fn a_leader_pointer_on_an_archive_without_a_leader_session_fails_closed() {
    let meta = FakeMeta::new();
    let mut manifest = manifest("team-id", "team", "explorer");
    // 旧档案缺 leader 会话记录：leader 身份无法确证，按固定失败处理，不退化成"没有身份"。
    manifest.leader_session = None;
    let layer = layer(&meta, Some(manifest));
    let mut pointer = membership_pointer();
    pointer.role = TeamRole::Leader;
    pointer.member_id = "leader".to_owned();
    layer
        .bind(&leader_session(), pointer)
        .await
        .expect("the fake session metadata accepts the pointer");

    let error = layer
        .resolve(&leader_session())
        .await
        .expect_err("a leader without a recorded leader session cannot be confirmed");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "membership points at an unknown team member".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_leader_pointer_from_another_session_reports_a_fixed_failure() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
    let mut pointer = membership_pointer();
    pointer.role = TeamRole::Leader;
    pointer.member_id = "leader".to_owned();
    // 指针说自己是 leader，但档案的 leader 会话是另一个：只有 leader 自己的会话才算 leader。
    bind_pointer(&layer, pointer).await;

    let error = layer
        .resolve(&session())
        .await
        .expect_err("another session cannot pass as the leader");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "membership points at an unknown team member".to_owned(),
        }
    );
}

#[tokio::test]
async fn an_undecodable_pointer_reports_a_fixed_failure() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
    write_raw(&meta, serde_json::json!(["not", "a", "pointer"])).await;

    let error = layer
        .resolve(&session())
        .await
        .expect_err("a malformed pointer is a failure, not an absent pointer");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: "the membership pointer could not be decoded".to_owned(),
        }
    );
}

#[tokio::test]
async fn bind_and_unbind_round_trip_through_the_session_meta() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
    let pointer = membership_pointer();

    bind_pointer(&layer, pointer.clone()).await;

    // 指针写在固定的 (plugin_name, name) 上，值就是六个契约字段。
    let written = meta
        .get(&session(), "codeagent.team", "membership")
        .expect("the pointer is written under the team plugin name");
    assert_eq!(
        serde_json::from_value::<MembershipPointer>(written).expect("the value is a pointer"),
        pointer
    );
    assert_eq!(
        meta.keys(&session()),
        vec![("codeagent.team".to_owned(), "membership".to_owned())],
        "the pointer is the only key the identity layer writes"
    );
    assert!(
        layer
            .resolve(&session())
            .await
            .expect("reading is fine")
            .is_some()
    );

    layer
        .unbind(&session())
        .await
        .expect("the fake session metadata accepts the deletion");

    assert_eq!(meta.get(&session(), "codeagent.team", "membership"), None);
    assert!(
        layer
            .resolve(&session())
            .await
            .expect("reading is fine")
            .is_none()
    );
}

#[tokio::test]
async fn unbinding_an_absent_pointer_is_not_a_failure() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, None);

    // 删除一个从没写过的键按幂等处理：解散团队与退出成员都会走到这里。
    layer
        .unbind(&session())
        .await
        .expect("deleting an absent key is idempotent");
    assert_eq!(meta.get(&session(), "codeagent.team", "membership"), None);
}

#[tokio::test]
async fn unbinding_a_pointer_from_a_closed_session_reports_a_metadata_failure() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, None);
    // 删除时上游说会话已关闭：这次删除没有落盘，按固定说明报出（不转发上游原文）。
    meta.script_delete_failure();

    let error = layer
        .unbind(&session())
        .await
        .expect_err("a closed session cannot drop a pointer");

    assert_eq!(
        error,
        AgentCoordinationError::Meta {
            detail: "the team membership pointer could not be removed".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_metadata_read_failure_is_reported_with_a_fixed_sentence() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, Some(manifest("team-id", "team", "explorer")));
    // 投影不可读是上游故障，不是"没有指针"：不能读成 `Ok(None)`，否则身份会被静默丢弃。
    meta.script_read_failure();

    let error = layer
        .resolve(&session())
        .await
        .expect_err("an unreadable projection is a failure");

    assert_eq!(
        error,
        AgentCoordinationError::Meta {
            detail: "the membership pointer could not be read".to_owned(),
        }
    );
}

#[tokio::test]
async fn writing_a_pointer_to_a_closed_session_reports_a_metadata_failure() {
    let meta = FakeMeta::new();
    let layer = layer(&meta, None);
    // 会话已关闭：上游拒绝写入，身份层给固定说明（上游原文可能含路径，不进 detail）。
    meta.script_not_active();

    let error = layer
        .bind(&session(), membership_pointer())
        .await
        .expect_err("a closed session cannot store a pointer");

    assert_eq!(
        error,
        AgentCoordinationError::Meta {
            detail: "the team membership pointer could not be written".to_owned(),
        }
    );
}

/// extras 里的四个键：与指针逐项相等。
fn extras_of(pointer: &MembershipPointer) -> BTreeMap<String, serde_json::Value> {
    BTreeMap::from([
        (
            "codeagent.team.name".to_owned(),
            serde_json::json!(pointer.member_name),
        ),
        (
            "codeagent.team.member".to_owned(),
            serde_json::json!(pointer.member_id),
        ),
        (
            "codeagent.team.color".to_owned(),
            serde_json::json!(pointer.color),
        ),
        (
            "codeagent.team.role".to_owned(),
            serde_json::to_value(pointer.role).expect("a role serialises"),
        ),
    ])
}

#[test]
fn extras_that_match_the_pointer_pass_the_cross_check() {
    let pointer = membership_pointer();

    assert!(cross_check(&pointer, &extras_of(&pointer)).expect("the identity is comparable"));
}

#[test]
fn an_absent_color_still_passes_when_it_matches_the_pointer() {
    let mut pointer = membership_pointer();
    pointer.color = None;

    // 没有识别色时 extras 里要显式给出 `null`：缺失与"没有颜色"是两件事。
    assert!(cross_check(&pointer, &extras_of(&pointer)).expect("the identity is comparable"));
}

#[test]
fn any_conflicting_extra_fails_the_cross_check() {
    let pointer = membership_pointer();
    let conflicting = [
        ("codeagent.team.name", serde_json::json!("someone-else")),
        (
            "codeagent.team.member",
            serde_json::json!("member-id-other"),
        ),
        ("codeagent.team.color", serde_json::json!("green")),
        ("codeagent.team.role", serde_json::json!("leader")),
    ];

    for (key, value) in conflicting {
        let mut extras = extras_of(&pointer);
        extras.insert(key.to_owned(), value);
        assert!(
            !cross_check(&pointer, &extras).expect("the identity is comparable"),
            "{key} must be compared"
        );
    }
}

#[test]
fn a_missing_extra_fails_the_cross_check() {
    let pointer = membership_pointer();

    for key in [
        "codeagent.team.name",
        "codeagent.team.member",
        "codeagent.team.color",
        "codeagent.team.role",
    ] {
        let mut extras = extras_of(&pointer);
        extras.remove(key);
        // 缺一个键就不是同一个身份：交叉校验只认逐项相等。
        assert!(
            !cross_check(&pointer, &extras).expect("the identity is comparable"),
            "{key} must be required"
        );
    }
}
