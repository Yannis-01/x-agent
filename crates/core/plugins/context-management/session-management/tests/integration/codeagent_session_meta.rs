//! `session-meta` 的集成测试：事实写入顺序、幂等、projection-cache 命中/落后/失效、旧条目投影、
//! 删除墓碑、内部 hook 与对外 `session/updated` 的边界。
//!
//! 事实源用真正的契约层 `Transcript` + 内存后端（可断言 append 顺序、operation_id、
//! expected_revision 与 reading 范围）；projection-cache 用内存 SQLite 并包一层记录写入顺序、
//! 可注入失败的 `StoreRecorder`；内部 hook 与外发通知都由 `FakeEventPort` 记录。

use crate::support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeagent_plugin_session_management::codeagent::session_meta::SessionMeta;
use codeagent_plugin_session_management::codeagent::session_meta::events::MetaEventPort;
use codeagent_plugin_session_management::codeagent::session_meta::store::{
    MetaRow, MetaStore, SqliteMetaStore,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangeDecision, MetaChangePayload,
    MetaChangeSource, MetaCreatePayload, MetaError, MetaReceipt, MetaResumePayload, MetaValue,
    SessionMetaApi, SessionMetaLifecycle, SessionMetaUpdatedPayload, SetSessionMetaParams,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    EntryBase, EntryInput, MetadataChangedEntry, MetadataEventSource,
};
use serde_json::json;
use support::*;
use tokio::sync::Notify;

/// hook 拦截策略：按字段名覆盖，未覆盖时用 `fallback`。
#[derive(Clone, Debug, Default)]
enum Policy {
    #[default]
    Allow,
    Modify(MetaValue),
    Reject(String),
}

/// 记录内部 hook 与对外 `session/updated` 的假事件端口。
#[derive(Default)]
struct FakeEventPort {
    /// 内部 hook 的调用记录，形如 `pre:name:set:value`。
    hooks: Arc<Mutex<Vec<String>>>,
    /// 对外公共通知；每次耐久提交只能出现一条。
    updated: Arc<Mutex<Vec<SessionMetaUpdatedPayload>>>,
    /// 每条 `updated` 通知外层的会话标识，与 `updated` 一一对应。
    updated_sessions: Arc<Mutex<Vec<SessionId>>>,
    policies: Mutex<HashMap<String, Policy>>,
}

impl FakeEventPort {
    fn with_policy(name: &str, policy: Policy) -> Arc<Self> {
        let port = Arc::new(Self::default());
        port.policies
            .lock()
            .unwrap()
            .insert(name.to_owned(), policy);
        port
    }

    fn policy_for(&self, name: &str) -> Policy {
        self.policies
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    fn record(&self, line: impl Into<String>) {
        self.hooks.lock().unwrap().push(line.into());
    }
}

fn show(value: &MetaValue) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}

fn source_name(source: MetaChangeSource) -> &'static str {
    match source {
        MetaChangeSource::Set => "set",
        MetaChangeSource::Delete => "delete",
        MetaChangeSource::Restore => "restore",
    }
}

impl MetaEventPort for FakeEventPort {
    fn change_pre<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, MetaChangeDecision> {
        self.record(format!(
            "pre:{}:{}:{}",
            payload.name,
            source_name(payload.source),
            show(&payload.value)
        ));
        let decision = match self.policy_for(&payload.name) {
            Policy::Allow => MetaChangeDecision::Allow,
            Policy::Modify(value) => MetaChangeDecision::Modify { value },
            Policy::Reject(reason) => MetaChangeDecision::Reject { reason },
        };
        Box::pin(async move { decision })
    }

    fn change_post<'a>(
        &'a self,
        _session_id: &'a SessionId,
        payload: MetaChangePayload,
    ) -> BoxFuture<'a, ()> {
        self.record(format!(
            "post:{}:{}:{}",
            payload.name,
            source_name(payload.source),
            show(&payload.value)
        ));
        Box::pin(async {})
    }

    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
        _payload: MetaCreatePayload,
    ) -> BoxFuture<'a, ()> {
        self.record(format!("create:{session_id}"));
        Box::pin(async {})
    }

    fn resume<'a>(
        &'a self,
        _session_id: &'a SessionId,
        payload: MetaResumePayload,
    ) -> BoxFuture<'a, ()> {
        self.record(format!(
            "resume:rebuilt={}:{}",
            payload.rebuilt,
            payload.applied.len()
        ));
        Box::pin(async {})
    }

    fn updated<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionMetaUpdatedPayload,
    ) -> BoxFuture<'a, ()> {
        self.updated_sessions
            .lock()
            .unwrap()
            .push(session_id.clone());
        self.updated.lock().unwrap().push(payload);
        Box::pin(async {})
    }
}

/// 包一层内存 SQLite：记录写入顺序、可注入写失败。
struct StoreRecorder {
    inner: SqliteMetaStore,
    log: Arc<Mutex<Vec<String>>>,
    fail_writes: Arc<AtomicBool>,
}

impl StoreRecorder {
    fn new() -> Self {
        Self {
            inner: SqliteMetaStore::open_in_memory().unwrap(),
            log: Arc::default(),
            fail_writes: Arc::default(),
        }
    }

    fn rows(&self, sid: &str) -> Vec<MetaRow> {
        self.inner.load(&SessionId::from(sid)).unwrap()
    }
}

impl MetaStore for StoreRecorder {
    fn upsert(&self, row: &MetaRow) -> Result<(), String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("upsert:{}/{}", row.plugin_name, row.name));
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err("disk full".to_string());
        }
        self.inner.upsert(row)
    }

    fn load(&self, session_id: &SessionId) -> Result<Vec<MetaRow>, String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("load:{}", session_id.as_str()));
        self.inner.load(session_id)
    }

    fn replace_session(
        &self,
        session_id: &SessionId,
        rows: &[MetaRow],
        transcript_revision: u64,
    ) -> Result<bool, String> {
        self.log.lock().unwrap().push(format!(
            "replace:{}:{}:{transcript_revision}",
            session_id.as_str(),
            rows.len()
        ));
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err("disk full".to_string());
        }
        self.inner
            .replace_session(session_id, rows, transcript_revision)
    }

    fn checkpoint(&self, session_id: &SessionId) -> Result<Option<u64>, String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("checkpoint:{}", session_id.as_str()));
        self.inner.checkpoint(session_id)
    }

    fn delete_key(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
    ) -> Result<(), String> {
        self.log.lock().unwrap().push(format!(
            "delete_key:{}/{}/{name}",
            session_id.as_str(),
            plugin_name
        ));
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err("disk full".to_string());
        }
        self.inner.delete_key(session_id, plugin_name, name)
    }

    fn delete_session(&self, session_id: &SessionId) -> Result<(), String> {
        self.log
            .lock()
            .unwrap()
            .push(format!("delete_session:{}", session_id.as_str()));
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err("disk full".to_string());
        }
        self.inner.delete_session(session_id)
    }
}

/// 测试夹具：内存转录后端、真实的契约层 `Transcript`、可观测的 projection-cache 与事件端口。
struct Harness {
    backend: InMemoryBackend,
    transcript: Arc<TranscriptService>,
    store: Arc<StoreRecorder>,
    port: Arc<FakeEventPort>,
    meta: SessionMeta,
}

fn harness() -> Harness {
    harness_with(Arc::new(FakeEventPort::default()))
}

fn harness_with(port: Arc<FakeEventPort>) -> Harness {
    let backend = InMemoryBackend::new();
    let transcript = transcript_service(&backend);
    let store = Arc::new(StoreRecorder::new());
    let clock = Arc::new(AtomicU64::new(0));
    let store_dyn: Arc<dyn MetaStore> = store.clone();
    let meta = SessionMeta::new(transcript.clone(), store_dyn, port.clone()).with_clock({
        let clock = clock.clone();
        Arc::new(move || clock.fetch_add(1, Ordering::SeqCst) + 1)
    });
    Harness {
        backend,
        transcript,
        store,
        port,
        meta,
    }
}

impl Harness {
    fn sid(&self) -> SessionId {
        SessionId::from("s")
    }

    /// 登记一个空转录（修订 0），供 `append_entry` 路由。
    fn seed_session(&self) {
        self.backend.seed(&self.sid(), Vec::new());
        // 生产路径里 session 在 create/open 成功后同步开门闩；测试显式补上这一步。
        self.meta.session_opened(&self.sid());
    }

    fn set_params(&self, name: &str, value: MetaValue) -> SetSessionMetaParams {
        SetSessionMetaParams {
            session_id: self.sid(),
            plugin_name: "p".to_owned(),
            name: name.to_owned(),
            value,
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        }
    }

    async fn set(&self, name: &str, value: MetaValue) -> MetaReceipt {
        self.meta.set(self.set_params(name, value)).await.unwrap()
    }

    /// 直接往转录追加一条 `MetadataChanged`（模拟其它写入方或崩溃前的写入）。
    async fn append_metadata(
        &self,
        plugin: &str,
        name: &str,
        value: Option<MetaValue>,
        projection: u64,
    ) {
        let source = if value.is_none() {
            MetadataEventSource::Delete
        } else {
            MetadataEventSource::Set
        };
        let entry = MetadataChangedEntry {
            base: EntryBase {
                session_id: "s".to_owned(),
            },
            plugin_name: plugin.to_owned(),
            name: name.to_owned(),
            deleted: value.is_none(),
            value,
            source,
            metadata_projection_revision: projection,
            expected_metadata_projection_revision: None,
        };
        self.transcript
            .api
            .append_entry(&self.sid(), EntryInput::MetadataChanged(entry), None, None)
            .await
            .unwrap();
    }

    fn metadata_entries(&self) -> Vec<serde_json::Value> {
        self.backend
            .entries(&self.sid())
            .into_iter()
            .filter(|entry| {
                entry["type"] == "attachment"
                    && entry["subtype"]
                        .as_str()
                        .is_some_and(|subtype| subtype.starts_with("metadata-change/"))
            })
            .collect()
    }
}

#[tokio::test]
async fn set_appends_metadata_changed_before_cache_update() {
    let h = harness();
    h.seed_session();
    let receipt = h.set("k", json!(1)).await;
    // 事实先进入转录：恰好一条 metadata-change attachment，带写入方与值。
    let entries = h.metadata_entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["type"], json!("attachment"));
    assert_eq!(entries[0]["subtype"], json!("metadata-change/k"));
    assert_eq!(entries[0]["isMute"], json!(true));
    assert!(entries[0].get("message").is_none());
    assert_eq!(entries[0]["plugin_name"], json!("p"));
    assert_eq!(entries[0]["name"], json!("k"));
    assert_eq!(entries[0]["value"], json!(1));
    assert_eq!(entries[0]["source"], json!("set"));
    assert_eq!(receipt.transcript_revision, 1);
    // 事件耐久提交后才写 projection-cache。
    assert_eq!(h.store.rows("s").len(), 1);
    assert_eq!(h.store.rows("s")[0].transcript_revision, 1);
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );

    // 反证：事件写入失败时，cache 与表都不能出现该值。
    let h = harness();
    h.seed_session();
    h.backend.fail_append(true);
    let error = h.meta.set(h.set_params("k", json!(1))).await.unwrap_err();
    assert!(matches!(error, MetaError::Persist { .. }));
    assert!(h.store.rows("s").is_empty());
    assert_eq!(h.meta.get(&h.sid(), "p", "k").await.unwrap(), None);
    assert!(h.port.updated.lock().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_system_metadata_changed_is_ignored() {
    let h = harness();
    h.backend.seed(
        &h.sid(),
        vec![serde_json::json!({
            "type": "system",
            "subtype": "metadata_changed",
            "plugin_name": "p",
            "name": "k",
            "value": 1,
            "deleted": false,
            "source": "set",
            "metadata_projection_revision": 1,
            "expected_metadata_projection_revision": null,
        })],
    );
    h.meta.session_opened(&h.sid());
    assert_eq!(h.meta.get(&h.sid(), "p", "k").await.unwrap(), None);
}

#[tokio::test]
async fn set_reject_does_not_append_event() {
    let port = FakeEventPort::with_policy("tag", Policy::Reject("reserved word".into()));
    let h = harness_with(port);
    h.seed_session();
    let error = h
        .meta
        .set(h.set_params("tag", json!("all")))
        .await
        .unwrap_err();
    assert!(
        matches!(error, MetaError::Rejected { plugin_name, name, reason }
            if plugin_name == "p" && name == "tag" && reason == "reserved word")
    );
    assert!(h.metadata_entries().is_empty());
    assert!(h.store.rows("s").is_empty());
    assert!(h.port.updated.lock().unwrap().is_empty());
    // 只有 change.pre，没有 change.post。
    assert_eq!(h.port.hooks.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn set_modifies_the_value_through_the_waterfall() {
    let port = FakeEventPort::with_policy("ai_title", Policy::Modify(json!("trimmed")));
    let h = harness_with(port);
    h.seed_session();
    let receipt = h.set("ai_title", json!("  too long  ")).await;
    assert_eq!(receipt.changed_entries[0].value, Some(json!("trimmed")));
    assert_eq!(h.metadata_entries()[0]["value"], json!("trimmed"));
    assert_eq!(
        h.meta.get(&h.sid(), "p", "ai_title").await.unwrap(),
        Some(json!("trimmed"))
    );
}

#[tokio::test]
async fn operation_id_retry_returns_original_receipt() {
    let h = harness();
    h.seed_session();
    let mut params = h.set_params("k", json!(1));
    params.operation_id = Some("op-1".to_owned());
    let first = h.meta.set(params.clone()).await.unwrap();
    let second = h.meta.set(params).await.unwrap();
    // 只追加了一条事实事件，两次回执指向同一修订。
    assert_eq!(h.metadata_entries().len(), 1);
    assert_eq!(second.transcript_revision, first.transcript_revision);
    assert_eq!(
        second.metadata_projection_revision,
        first.metadata_projection_revision
    );
    assert!(second.changed_entries.is_empty());
    // 幂等参数确实随 append_entry 传给了转录层。
    let calls = h.backend.append_calls();
    assert_eq!(calls[1].operation_id.as_deref(), Some("op-1"));
}

#[tokio::test]
async fn cache_hit_does_not_read_transcript() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    // 恢复一次，建立可信 checkpoint（尾部补 replay 读到空）。
    h.meta.on_state_restored(&h.sid()).await;
    let reads = h.backend.read_calls().len();
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
    assert!(h.meta.snapshot(&h.sid()).await.unwrap().len() == 1);
    assert_eq!(
        h.backend.read_calls().len(),
        reads,
        "cache 命中时不得读转录"
    );
}

#[tokio::test]
async fn stale_cache_replays_only_tail_events() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    h.meta.on_state_restored(&h.sid()).await;
    // 另一个写入方（或崩溃前）追加了一条事实，cache 落后。
    h.append_metadata("p", "k2", Some(json!(2)), 2).await;
    h.meta.on_state_restored(&h.sid()).await;
    let last = h.backend.read_calls().last().cloned().unwrap();
    assert_eq!(last.from, 2, "只从 checkpoint 之后补 replay");
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k2").await.unwrap(),
        Some(json!(2))
    );
}

#[tokio::test]
async fn cached_batch_requires_projection_cover_scanned_tail() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    let sid = h.sid();
    let covered = h
        .meta
        .get_session_metas_cached_batch(&[(sid.clone(), 1_u64)])
        .await
        .unwrap();
    assert_eq!(covered.get(&sid).map(|snapshot| snapshot.len()), Some(1));
    let ahead = h
        .meta
        .get_session_metas_cached_batch(&[(sid.clone(), 2_u64)])
        .await
        .unwrap();
    assert!(
        ahead.is_empty(),
        "水位落后的会话必须回退完整 reconcile，不能批量返回旧快照"
    );
    // 直接追加（模拟崩溃前/其他写入方）：缓存水位仍停在 1，列表批量读取必须回退。
    h.append_metadata("p", "k2", Some(json!(2)), 2).await;
    h.meta.on_state_restored(&sid).await;
    let repaired = h.meta.get_session_metas(&sid).await.unwrap();
    assert_eq!(repaired.len(), 2_usize);
    let covered = h
        .meta
        .get_session_metas_cached_batch(&[(sid.clone(), 2_u64)])
        .await
        .unwrap();
    assert_eq!(covered.get(&sid).map(|snapshot| snapshot.len()), Some(2));
}

#[tokio::test]
async fn invalid_cache_rebuilds_from_transcript() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    // 把 cache 行改成不可信版本，并丢弃内存投影。
    let mut row = h.store.rows("s")[0].clone();
    row.projection_version = 0;
    h.store.inner.replace_session(&h.sid(), &[row], 1).unwrap();
    let store_dyn: Arc<dyn MetaStore> = h.store.clone();
    let fresh = SessionMeta::new(h.transcript.clone(), store_dyn, h.port.clone());
    fresh.session_opened(&h.sid());
    fresh.on_state_restored(&h.sid()).await;
    let last = h.backend.read_calls().last().cloned().unwrap();
    assert_eq!(last.from, 1, "失效 cache 必须从事件起点完整重建");
    assert_eq!(fresh.get(&h.sid(), "p", "k").await.unwrap(), Some(json!(1)));
    // 重建后回写了可信版本。
    assert_eq!(
        h.store.rows("s")[0].projection_version,
        META_PROJECTION_VERSION
    );
}

#[tokio::test]
async fn sqlite_cache_failure_does_not_erase_transcript_fact() {
    let h = harness();
    h.seed_session();
    h.store.fail_writes.store(true, Ordering::SeqCst);
    let receipt = h.set("k", json!(1)).await;
    assert_eq!(receipt.transcript_revision, 1);
    assert_eq!(h.metadata_entries().len(), 1);
    assert!(h.store.rows("s").is_empty());
    // 内存投影仍然有效。
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );

    // 下一次恢复从事件日志重建（旧 cache 为空也不影响事实）。
    h.store.fail_writes.store(false, Ordering::SeqCst);
    let store_dyn: Arc<dyn MetaStore> = h.store.clone();
    let fresh = SessionMeta::new(h.transcript.clone(), store_dyn, h.port.clone());
    fresh.session_opened(&h.sid());
    fresh.on_state_restored(&h.sid()).await;
    assert_eq!(fresh.get(&h.sid(), "p", "k").await.unwrap(), Some(json!(1)));
    assert_eq!(h.store.rows("s").len(), 1);
}

#[tokio::test]
async fn cache_is_keyed_by_plugin_name_and_name() {
    let h = harness();
    h.seed_session();
    let mut first = h.set_params("k", json!("from-p1"));
    first.plugin_name = "p1".to_owned();
    h.meta.set(first).await.unwrap();
    let mut second = h.set_params("k", json!("from-p2"));
    second.plugin_name = "p2".to_owned();
    h.meta.set(second).await.unwrap();
    assert_eq!(
        h.meta.get(&h.sid(), "p1", "k").await.unwrap(),
        Some(json!("from-p1"))
    );
    assert_eq!(
        h.meta.get(&h.sid(), "p2", "k").await.unwrap(),
        Some(json!("from-p2"))
    );
    let snapshot = h.meta.snapshot(&h.sid()).await.unwrap();
    assert_eq!(snapshot.len(), 2);
    assert_eq!(h.store.rows("s").len(), 2);
}

#[tokio::test]
async fn restore_does_not_append_duplicate_metadata_events() {
    let h = harness();
    h.seed_session();
    h.set("a", json!(1)).await;
    h.set("b", json!(2)).await;
    let before = h.backend.entries(&h.sid()).len();
    let updated_before = h.port.updated.lock().unwrap().len();
    h.meta.on_state_restored(&h.sid()).await;
    h.meta.on_state_restored(&h.sid()).await;
    assert_eq!(h.backend.entries(&h.sid()).len(), before);
    assert_eq!(h.metadata_entries().len(), 2);
    // 恢复只发内部 resume，不发公共 `session/updated`。
    assert_eq!(h.port.updated.lock().unwrap().len(), updated_before);
    assert!(
        h.port
            .hooks
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("resume:"))
            .count()
            >= 2
    );
}

#[tokio::test]
async fn legacy_metadata_entries_can_be_projected() {
    let h = harness();
    h.backend.seed(
        &h.sid(),
        vec![
            json!({
                "type": "custom-title",
                "session_id": "s",
                "custom_title": "Legacy title",
            }),
            json!({
                "type": "tag",
                "session_id": "s",
                "tag": "archived",
            }),
            json!({
                "type": "session-metadata",
                "session_id": "s",
                "metadata": {"model": "opus", "theme": "dark"},
            }),
            json!({
                "type": "worktree-state",
                "session_id": "s",
                "worktree_session": {"worktree_path": "/tmp/wt"},
            }),
        ],
    );
    h.meta.on_state_restored(&h.sid()).await;
    assert_eq!(
        h.meta
            .get(&h.sid(), "session-meta-title", "custom_title")
            .await
            .unwrap(),
        Some(json!("Legacy title"))
    );
    assert_eq!(
        h.meta
            .get(&h.sid(), "session-archive", "tag")
            .await
            .unwrap(),
        Some(json!("archived"))
    );
    assert_eq!(
        h.meta.get(&h.sid(), "legacy", "model").await.unwrap(),
        Some(json!("opus"))
    );
    assert_eq!(
        h.meta
            .get(&h.sid(), "session-worktree", "worktree")
            .await
            .unwrap(),
        Some(json!({"worktree_path": "/tmp/wt"}))
    );
    // 后续新事实（赞助元数据）优先于旧条目。
    h.append_metadata(
        "session-meta-title",
        "custom_title",
        Some(json!("New title")),
        1,
    )
    .await;
    h.meta.on_state_restored(&h.sid()).await;
    assert_eq!(
        h.meta
            .get(&h.sid(), "session-meta-title", "custom_title")
            .await
            .unwrap(),
        Some(json!("New title"))
    );
    // 旧条目保留在转录里，不被删除。
    assert_eq!(h.backend.entries(&h.sid()).len(), 5);
}

#[tokio::test]
async fn delete_metadata_appends_tombstone_event() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    let receipt = h
        .meta
        .remove(DeleteSessionMetaParams {
            session_id: h.sid(),
            plugin_name: "p".to_owned(),
            name: "k".to_owned(),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();
    assert_eq!(receipt.changed_entries.len(), 1);
    assert_eq!(receipt.changed_entries[0].value, None);
    let entries = h.metadata_entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1]["value"], serde_json::Value::Null);
    assert_eq!(entries[1]["source"], json!("delete"));
    assert_eq!(h.meta.get(&h.sid(), "p", "k").await.unwrap(), None);
    assert!(h.store.rows("s").is_empty());
    // 事实事件没有被物理删除。
    assert_eq!(entries.len(), 2);
}

#[tokio::test]
async fn public_metadata_change_emits_one_session_updated() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    let updated = h.port.updated.lock().unwrap().clone();
    assert_eq!(updated.len(), 1);
    assert_eq!(h.port.updated_sessions.lock().unwrap()[0], h.sid());
    assert_eq!(updated[0].transcript_revision, 1);
    assert_eq!(updated[0].metadata_projection_revision, 1);
    assert_eq!(updated[0].projection_version, META_PROJECTION_VERSION);
    assert_eq!(updated[0].changed_entries.len(), 1);
    assert_eq!(
        h.port
            .hooks
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.starts_with("post:"))
            .count(),
        1
    );
}

#[tokio::test]
async fn internal_hooks_are_not_public_metadata_protocol() {
    let h = harness();
    h.seed_session();
    h.meta
        .on_session_created(&h.sid(), Default::default())
        .await;
    h.set("k", json!(1)).await;
    h.meta.on_state_restored(&h.sid()).await;
    h.meta.on_session_closed(&h.sid()).await;
    // 内部 hook 只出现在 hooks 记录里：create / pre / post / resume。
    let hooks = h.port.hooks.lock().unwrap().clone();
    assert!(hooks.iter().any(|line| line.starts_with("create:")));
    assert!(hooks.iter().any(|line| line.starts_with("pre:")));
    assert!(hooks.iter().any(|line| line.starts_with("post:")));
    assert!(hooks.iter().any(|line| line.starts_with("resume:")));
    // 公共通知只有一次 `session/updated`。
    assert_eq!(h.port.updated.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn stale_expected_projection_revision_is_rejected_before_append() {
    let h = harness();
    h.seed_session();
    h.set("a", json!(1)).await;
    let mut params = h.set_params("b", json!(2));
    params.expected_metadata_projection_revision = Some(9);
    let error = h.meta.set(params).await.unwrap_err();
    assert!(matches!(
        error,
        MetaError::Stale {
            expected: 9,
            actual: 1
        }
    ));
    assert_eq!(h.metadata_entries().len(), 1);
}

#[tokio::test]
async fn expected_revision_is_forwarded_to_the_transcript() {
    let h = harness();
    h.seed_session();
    h.set("a", json!(1)).await;
    let mut params = h.set_params("b", json!(2));
    params.expected_revision = Some(1);
    h.meta.set(params).await.unwrap();
    let last = h.backend.append_calls().last().cloned().unwrap();
    assert_eq!(last.expected_revision, Some(1));
}

#[tokio::test]
async fn restore_failure_keeps_the_old_cache_for_diagnosis() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    h.meta.on_state_restored(&h.sid()).await;
    let checkpoint_before = h.meta.checkpoint(&h.sid()).unwrap();
    // 让转录读取失败：恢复报错，但旧 checkpoint 保留供诊断。
    h.backend.fail_reads(true);
    h.meta.on_state_restored(&h.sid()).await;
    assert_eq!(h.meta.checkpoint(&h.sid()), Some(checkpoint_before));
    // 读取时补 reconcile 失败 → 明确错误，而不是把旧 cache 当成最新事实。
    assert!(h.meta.get(&h.sid(), "p", "k").await.is_err());
    // 读取恢复后重新可用。
    h.backend.fail_reads(false);
    h.meta.on_state_restored(&h.sid()).await;
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
}

#[tokio::test]
async fn session_closed_clears_the_cache_but_keeps_the_rows() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    assert_eq!(h.meta.cached_sessions(), 1);
    h.meta.on_session_closed(&h.sid()).await;
    assert_eq!(h.meta.cached_sessions(), 0);
    assert_eq!(h.store.rows("s").len(), 1);
    // 再次读取时从表/事件恢复。
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
}

#[tokio::test]
async fn delete_session_meta_removes_rows_and_cache() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    h.meta.delete(&h.sid()).await.unwrap();
    assert!(h.store.rows("s").is_empty());
    assert_eq!(h.meta.cached_sessions(), 0);
}

#[tokio::test]
async fn no_metadata_means_empty_snapshot_without_error() {
    let h = harness();
    h.backend.seed(&SessionId::from("fresh"), Vec::new());
    let snapshot = h.meta.snapshot(&SessionId::from("fresh")).await.unwrap();
    assert!(snapshot.is_empty());
    assert_eq!(
        h.meta
            .get(&SessionId::from("fresh"), "p", "k")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn projection_rows_record_the_write_clock() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    assert!(h.store.rows("s")[0].updated_at >= 1);
}

/// 轮询等待条件成立（与生产代码无关，只为并发用例提供确定性的时序断言点）。
async fn wait_for(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition was not met in time");
}

/// 并发回归：修订较大的写入先完成投影提交，修订较小的写入随后完成。
///
/// 旧实现会无条件写入本次 value，再用 `max()` 推进 checkpoint，结果缓存里留下修订 10 的旧值
/// 却声称已经追平修订 11；等价地，SQLite 里也会出现"水位 11 + 旧值"。
#[tokio::test]
async fn higher_revision_survives_a_slower_lower_revision_commit() {
    let h = harness();
    h.seed_session();
    // 基线：k=0 落在修订 1，让两次并发写入都从「已追平」的投影出发。
    h.set("k", json!(0)).await;
    let release = Arc::new(Notify::new());
    // 下一次 append 会在条目落盘后（修订已分配）停住，制造"高修订先完成"的时序。
    h.backend.hold_append(release.clone());
    let slow = {
        let meta = h.meta.clone();
        let params = h.set_params("k", json!("slow"));
        tokio::spawn(async move { meta.set(params).await })
    };
    // 等慢写入拿到修订 2 并停在 append 里。
    wait_for(|| h.backend.append_calls().len() == 2).await;
    // 快写入拿到修订 3，并完成投影提交。
    let fast = h.set("k", json!("fast")).await;
    assert_eq!(fast.transcript_revision, 3);
    // 放行慢写入：它带着较小的修订完成，不能把值或水位改回去。
    release.notify_one();
    let slow = slow.await.unwrap().unwrap();
    assert_eq!(slow.transcript_revision, 2);
    // 内存投影保存较高修订的值，checkpoint 也停在那里。
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!("fast"))
    );
    let checkpoint = h.meta.checkpoint(&h.sid()).unwrap();
    assert_eq!(checkpoint.transcript_revision, 3);
    // projection-cache 同样不能被降级：值是 fast，水位是 3。
    let rows = h.store.rows("s");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].transcript_revision, 3);
    assert_eq!(rows[0].value, json!("fast"));
    // 两条事实都保留在转录里（旧提交不丢事件，只是不再回写投影）。
    let entries = h.metadata_entries();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[1]["value"], json!("slow"));
    assert_eq!(entries[2]["value"], json!("fast"));
}

/// 并发回归：被更晚提交越过的写入不再补发 `session/updated`，避免用旧修订发通知。
#[tokio::test]
async fn a_superseded_commit_does_not_emit_a_second_session_updated() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(0)).await;
    let updated_after_baseline = h.port.updated.lock().unwrap().len();
    let release = Arc::new(Notify::new());
    h.backend.hold_append(release.clone());
    let slow = {
        let meta = h.meta.clone();
        let params = h.set_params("k", json!("slow"));
        tokio::spawn(async move { meta.set(params).await })
    };
    wait_for(|| h.backend.append_calls().len() == 2).await;
    h.set("k", json!("fast")).await;
    let updated_after_fast = h.port.updated.lock().unwrap().len();
    assert_eq!(updated_after_fast, updated_after_baseline + 1);
    release.notify_one();
    let slow = slow.await.unwrap().unwrap();
    assert!(slow.changed_entries.is_empty());
    // 慢写入没有额外发布通知：通知数保持不变。
    assert_eq!(h.port.updated.lock().unwrap().len(), updated_after_fast);
}

/// 并发契约：`metadata_projection_revision` 只是辅助水位，并发下允许重复；事实先后一律以
/// `transcript_revision` 为准。
#[tokio::test]
async fn metadata_projection_revision_is_auxiliary_and_may_repeat() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(0)).await;
    let release = Arc::new(Notify::new());
    h.backend.hold_append(release.clone());
    let slow = {
        let meta = h.meta.clone();
        let params = h.set_params("k", json!("slow"));
        tokio::spawn(async move { meta.set(params).await })
    };
    wait_for(|| h.backend.append_calls().len() == 2).await;
    h.set("k", json!("fast")).await;
    release.notify_one();
    slow.await.unwrap().unwrap();
    let entries = h.metadata_entries();
    assert_eq!(entries.len(), 3);
    // 两次并发写入都基于同一个水位估算，得到相同的辅助序号……
    assert_eq!(entries[1]["metadata_projection_revision"], json!(2));
    assert_eq!(entries[2]["metadata_projection_revision"], json!(2));
    // ……但它们的 transcript 修订严格递增，事实先后由后者表达。
    assert_eq!(entries[1]["value"], json!("slow"));
    assert_eq!(entries[2]["value"], json!("fast"));
    assert_eq!(h.meta.checkpoint(&h.sid()).unwrap().transcript_revision, 3);
}

/// 并发回归：reconcile 与写入交错时，旧的 reconcile 结果不能覆盖更新的写入。
///
/// 顺序由会话写锁保证：reconcile 先持锁完成"读取 + 落盘"，写入随后追加并覆盖投影；测试用
/// 数据访问日志断言两者的落盘顺序与最终内容。
#[tokio::test]
async fn reconcile_does_not_overwrite_a_concurrent_newer_write() {
    let h = harness();
    h.seed_session();
    // 让读取在返回前让出执行权，制造 reconcile 与写入的交错窗口。
    h.backend.yield_reads(true);
    let read = {
        let meta = h.meta.clone();
        let sid = h.sid();
        tokio::spawn(async move { meta.snapshot(&sid).await })
    };
    // 等 reconcile 已经进入（持锁）并读过 projection-cache。
    wait_for(|| {
        h.store
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("load:"))
    })
    .await;
    let write = {
        let meta = h.meta.clone();
        let params = h.set_params("k", json!(1));
        tokio::spawn(async move { meta.set(params).await })
    };
    let snapshot = read.await.unwrap().unwrap();
    assert!(snapshot.is_empty());
    let receipt = write.await.unwrap().unwrap();
    assert_eq!(receipt.transcript_revision, 1);
    // 写入是最后一次落盘：空投影（修订 0）在前，修订 1 的快照在后。
    let replaces: Vec<String> = h
        .store
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.starts_with("replace:"))
        .cloned()
        .collect();
    assert_eq!(replaces, ["replace:s:0:0", "replace:s:1:1"]);
    let rows = h.store.rows("s");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].transcript_revision, 1);
    assert_eq!(rows[0].value, json!(1));
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
}

/// 并发回归：projection-cache 的落盘也受水位保护——较旧的快照即使写进来也会被跳过。
#[tokio::test]
async fn an_older_projection_cannot_downgrade_the_rows() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    assert_eq!(h.store.rows("s")[0].transcript_revision, 1);
    // 模拟一次"迟到的旧快照"直接打到存储层：必须被事务内的水位校验拦下。
    let stale_rows = h.store.rows("s");
    let older = h
        .store
        .replace_session(&h.sid(), &stale_rows, 0)
        .expect("store is healthy");
    assert!(!older);
    assert_eq!(h.store.rows("s")[0].transcript_revision, 1);
    assert_eq!(h.store.rows("s")[0].value, json!(1));
}

// ---- 关闭语义与锁回收 ----

/// 恢复不是新建：`session-management/session-meta/create` 只在新会话上运行一次，恢复只重建投影，不覆盖已有值。
#[tokio::test]
async fn restoring_a_session_does_not_replay_the_create_hook() {
    let h = harness();
    h.seed_session();
    h.meta
        .on_session_created(&h.sid(), Default::default())
        .await;
    h.set("title", json!("kept")).await;
    h.meta.on_session_closed(&h.sid()).await;
    // 生产路径里 session 在 open 成功后重新开门闩；测试补上这一步。
    h.meta.session_opened(&h.sid());
    h.meta.on_state_restored(&h.sid()).await;
    let creates = h
        .port
        .hooks
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.starts_with("create:"))
        .count();
    assert_eq!(creates, 1, "create hook 只属于新建，恢复不得重跑");
    assert_eq!(
        h.meta.get(&h.sid(), "p", "title").await.unwrap(),
        Some(json!("kept"))
    );
    assert_eq!(h.meta.cached_sessions(), 1, "恢复仍要正常重建投影");
    assert!(
        h.port
            .hooks
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("resume:"))
    );
}

/// 关闭要等在途提交归还许可后才清投影：在途写入（关闭前已拿到许可）照常生效并通知，
/// 但清理之后缓存不会回生，也不会出现"事件已落盘、投影却没更新"的半途状态。
#[tokio::test]
async fn close_waits_for_an_in_flight_commit_then_clears_the_projection() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    let updated_before = h.port.updated.lock().unwrap().len();
    let release = Arc::new(Notify::new());
    h.backend.hold_append(release.clone());
    let in_flight = {
        let meta = h.meta.clone();
        let params = h.set_params("k", json!(2));
        tokio::spawn(async move { meta.set(params).await })
    };
    // 等事件已经落盘、提交停在 append 返回之前（此时它持有许可，还没拿到会话锁）。
    wait_for(|| h.backend.append_calls().len() == 2).await;
    let closing = {
        let meta = h.meta.clone();
        let session = h.sid();
        tokio::spawn(async move { meta.on_session_closed(&session).await })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!closing.is_finished(), "关闭必须等在途提交归还许可");
    assert_eq!(h.meta.cached_sessions(), 1, "排空之前不清投影");
    release.notify_one();
    let receipt = in_flight.await.unwrap().unwrap();
    closing.await.unwrap();
    assert!(
        !receipt.changed_entries.is_empty(),
        "关闭排空前的在途提交照常生效并通知"
    );
    assert_eq!(h.meta.cached_sessions(), 0, "缓存不得回生");
    assert_eq!(h.port.updated.lock().unwrap().len(), updated_before + 1);
    // 事实与投影行都保留：读取仍能拿到新值，但只读不写回缓存。
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(2))
    );
    assert_eq!(
        h.meta.cached_sessions(),
        0,
        "读路径也不得把关闭的缓存写回来"
    );
}

/// 关闭与两个在途提交交错：关闭排空两者后才清投影；先到的那次按其修订顺序生效，
/// 被更晚修订越过的提交不再通知（不重复、不倒退）。
#[tokio::test]
async fn close_drains_two_in_flight_commits_before_clearing() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(0)).await;
    let baseline = h.port.updated.lock().unwrap().len();
    let release_first = Arc::new(Notify::new());
    h.backend.hold_append(release_first.clone());
    let first = {
        let meta = h.meta.clone();
        let params = h.set_params("a", json!(1));
        tokio::spawn(async move { meta.set(params).await })
    };
    wait_for(|| h.backend.append_calls().len() == 2).await;
    // 第二次 append 不再被门挡住（hold 只消费一次），它会先完成并越过第一次的修订。
    let second = {
        let meta = h.meta.clone();
        let params = h.set_params("b", json!(2));
        tokio::spawn(async move { meta.set(params).await })
    };
    wait_for(|| h.backend.append_calls().len() == 3).await;
    let closing = {
        let meta = h.meta.clone();
        let session = h.sid();
        tokio::spawn(async move { meta.on_session_closed(&session).await })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!closing.is_finished(), "关闭必须等第一个提交归还许可");
    release_first.notify_one();
    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    closing.await.unwrap();
    assert!(
        first.changed_entries.is_empty(),
        "被更晚修订越过的提交不重复通知"
    );
    assert!(!second.changed_entries.is_empty());
    assert_eq!(
        h.meta.cached_sessions(),
        0,
        "清理之后两个提交都不得写回缓存"
    );
    assert_eq!(
        h.port.updated.lock().unwrap().len(),
        baseline + 1,
        "只有按修订顺序生效的那次提交发通知"
    );
    // 库里保留关闭排空结束时的投影快照：a 与 b 都已按修订顺序应用。
    let rows = h.store.rows("s");
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, vec!["a", "b", "k"]);
}

/// 恢复会解除关闭标记：之后同一会话可以继续写入并再次通知。
#[tokio::test]
async fn a_restored_session_accepts_metadata_writes_again() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    h.meta.on_session_closed(&h.sid()).await;
    // 生产路径里 session 在 open 成功后重新开门闩。
    h.meta.session_opened(&h.sid());
    h.meta.on_state_restored(&h.sid()).await;
    h.set("k", json!(2)).await;
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(2))
    );
    assert_eq!(h.port.updated.lock().unwrap().len(), 2);
}

/// 关闭后的写入被明确拒绝，而且不会先追加一条事实事件再"半生效"。
#[tokio::test]
async fn writes_after_close_are_rejected_without_appending() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    h.meta.on_session_closed(&h.sid()).await;
    let appends = h.backend.append_calls().len();
    let updated = h.port.updated.lock().unwrap().len();
    let error = h.meta.set(h.set_params("k", json!(2))).await.unwrap_err();
    assert!(matches!(error, MetaError::NotActive { .. }));
    assert_eq!(
        h.backend.append_calls().len(),
        appends,
        "关闭后不得追加元数据事实"
    );
    assert_eq!(h.port.updated.lock().unwrap().len(), updated);
    // 读取不受影响：投影行还在，值仍是关闭前最后的值。
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
}

/// 关闭会话的投影仍可读，但读取不驻留、关闭也不删投影行。
#[tokio::test]
async fn closed_session_metadata_remains_readable() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    h.meta.on_session_closed(&h.sid()).await;
    assert_eq!(h.meta.cached_sessions(), 0);
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
    assert_eq!(h.meta.snapshot(&h.sid()).await.unwrap().len(), 1);
    assert_eq!(h.meta.cached_sessions(), 0, "关闭会话的读取不得让投影驻留");
    assert_eq!(h.store.rows("s").len(), 1, "关闭不删投影行");
}

/// 从未在本进程打开过的会话（列表/详情场景）也要能读到投影。
#[tokio::test]
async fn metadata_reads_do_not_require_a_registered_session() {
    let h = harness();
    h.seed_session();
    h.set("k", json!("v")).await;
    let store_dyn: Arc<dyn MetaStore> = h.store.clone();
    let fresh = SessionMeta::new(h.transcript.clone(), store_dyn, h.port.clone());
    assert_eq!(
        fresh.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!("v")),
        "读取不要求活跃登记"
    );
    assert_eq!(fresh.cached_sessions(), 0, "只读路径不得安装投影");
    assert_eq!(fresh.snapshot(&h.sid()).await.unwrap().len(), 1);
}

/// 关闭被取消后，重试能完成排空与清理；期间已拿到许可的写入仍按顺序完成。
#[tokio::test]
async fn a_cancelled_close_is_finished_by_a_retry() {
    let h = harness();
    h.seed_session();
    h.set("k", json!(1)).await;
    let release = Arc::new(Notify::new());
    h.backend.hold_append(release.clone());
    let in_flight = {
        let meta = h.meta.clone();
        let params = h.set_params("k", json!(2));
        tokio::spawn(async move { meta.set(params).await })
    };
    wait_for(|| h.backend.append_calls().len() == 2).await;
    let closing = {
        let meta = h.meta.clone();
        let session = h.sid();
        tokio::spawn(async move { meta.on_session_closed(&session).await })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    closing.abort();
    let _ = closing.await;
    release.notify_one();
    in_flight.await.unwrap().unwrap();
    // 重试收尾：同代次、排空后清缓存。
    h.meta.on_session_closed(&h.sid()).await;
    assert_eq!(h.meta.cached_sessions(), 0);
    assert!(matches!(
        h.meta.set(h.set_params("k", json!(3))).await.unwrap_err(),
        MetaError::NotActive { .. }
    ));
}

/// 关闭后锁槽位回收：反复 create/close 不让锁表增长。
#[tokio::test]
async fn lock_slots_are_reclaimed_after_close() {
    let h = harness();
    for round in 0..3 {
        h.seed_session();
        h.set("k", json!(round)).await;
        h.meta.on_session_closed(&h.sid()).await;
    }
    assert_eq!(h.meta.lock_slots(), 0, "关闭后锁槽位必须回收");
    assert_eq!(h.meta.cached_sessions(), 0);
}

/// 只登记转录、不开门闩：相当于服务重启后尚未加载，或已经关闭的会话。
async fn seed_unregistered(h: &Harness) {
    h.transcript
        .api
        .create_transcripts(&h.sid(), std::path::Path::new("/proj"), None)
        .await
        .expect("登记一个尚未落盘的转录");
}

/// 未登记会话上的离线写入：事实进入转录、投影行落表，换一个进程也能读到新值。
#[tokio::test]
async fn a_detached_write_reaches_a_session_that_is_not_registered() {
    let h = harness();
    seed_unregistered(&h).await;
    let receipt = h
        .meta
        .set_detached(h.set_params("k", json!("v")))
        .await
        .unwrap();

    assert_eq!(receipt.transcript_revision, 1);
    assert_eq!(h.metadata_entries().len(), 1);
    assert_eq!(h.store.rows("s").len(), 1, "离线写入要把投影行落表");
    let store_dyn: Arc<dyn MetaStore> = h.store.clone();
    let fresh = SessionMeta::new(h.transcript.clone(), store_dyn, h.port.clone());
    assert_eq!(
        fresh.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!("v"))
    );
    assert_eq!(h.meta.cached_sessions(), 0, "未登记会话的投影不得驻留内存");
    assert_eq!(h.meta.lock_slots(), 0, "离线写入结束后回收锁槽位");
    assert_eq!(
        h.port.updated.lock().unwrap().len(),
        1,
        "离线写入同样对外发布一次 session/updated"
    );
}

/// 离线写入必须显式选择：普通写入对未登记会话仍然拒绝，且不追加事实。
#[tokio::test]
async fn a_regular_write_still_requires_a_registered_session() {
    let h = harness();
    seed_unregistered(&h).await;

    assert!(matches!(
        h.meta.set(h.set_params("k", json!(1))).await.unwrap_err(),
        MetaError::NotActive { .. }
    ));
    assert!(h.metadata_entries().is_empty());
}

/// 会话已登记时，离线写入与普通写入走同一条提交链路，内存投影照常更新。
#[tokio::test]
async fn a_detached_write_on_a_registered_session_updates_the_in_memory_projection() {
    let h = harness();
    h.seed_session();

    h.meta
        .set_detached(h.set_params("k", json!(1)))
        .await
        .unwrap();

    assert_eq!(h.meta.cached_sessions(), 1);
    assert_eq!(
        h.meta.get(&h.sid(), "p", "k").await.unwrap(),
        Some(json!(1))
    );
    assert_eq!(h.store.rows("s").len(), 1);
}

/// 正在关闭的会话上，离线写入同样被拒绝，且不追加事实。
#[tokio::test]
async fn a_detached_write_is_rejected_while_the_session_is_closing() {
    let h = harness();
    h.seed_session();
    let generation = h.meta.begin_closing(&h.sid()).unwrap();

    assert!(matches!(
        h.meta
            .set_detached(h.set_params("k", json!(2)))
            .await
            .unwrap_err(),
        MetaError::NotActive { .. }
    ));
    assert!(h.metadata_entries().is_empty());
    h.meta.finish_closing(&h.sid(), generation).await;
}

/// 同一未登记会话上的并发离线写入按转录顺序叠加：投影行包含两次写入。
#[tokio::test]
async fn concurrent_detached_writes_are_projected_in_transcript_order() {
    let h = harness();
    seed_unregistered(&h).await;

    let (first, second) = tokio::join!(
        h.meta.set_detached(h.set_params("a", json!(1))),
        h.meta.set_detached(h.set_params("b", json!(2))),
    );
    first.unwrap();
    second.unwrap();

    assert_eq!(h.metadata_entries().len(), 2);
    let mut names: Vec<String> = h
        .store
        .rows("s")
        .iter()
        .map(|row| row.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["a", "b"]);
    // 每次写入各自是最新修订时各通知一次；被更晚的提交越过的那次不重复通知。
    let notifications = h.port.updated.lock().unwrap().len();
    assert_eq!(
        (1_usize..=2_usize).contains(&notifications),
        true,
        "通知次数在 1 到 2 之间，实际为 {notifications}"
    );
}

/// 已关闭会话上的离线删除：追加墓碑后投影行消失，新进程读到的是「不存在」。
#[tokio::test]
async fn a_detached_delete_appends_a_tombstone_for_a_closed_session() {
    let h = harness();
    h.seed_session();
    h.set("k", json!("v")).await;
    h.meta.on_session_closed(&h.sid()).await;

    h.meta
        .remove_detached(DeleteSessionMetaParams {
            session_id: h.sid(),
            plugin_name: "p".to_owned(),
            name: "k".to_owned(),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        })
        .await
        .unwrap();

    assert_eq!(h.store.rows("s").len(), 0);
    let store_dyn: Arc<dyn MetaStore> = h.store.clone();
    let fresh = SessionMeta::new(h.transcript.clone(), store_dyn, h.port.clone());
    assert_eq!(fresh.get(&h.sid(), "p", "k").await.unwrap(), None);
    assert_eq!(h.meta.cached_sessions(), 0);
}
