//! `session-meta` 在分叉会话创建时继承来源会话元数据的集成测试。
//!
//! 真实 `SessionMeta` + 内存转录后端：来源会话与新会话各有自己的转录；`created` 的附带参数按
//! `ForkOrigin::into_create_params` 生成，与 `fork_session` 发布的一致。断言全部经公开接口完成：
//! 元数据读取、转录里的 `MetadataChanged` 事实、内部 hook 与对外 `session/updated` 的记录。

use crate::support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use codeagent_plugin_session_management::codeagent::session::fork_origin::{
    ForkOrigin, ForkRequestParams,
};
use codeagent_plugin_session_management::codeagent::session_meta::SessionMeta;
use codeagent_plugin_session_management::codeagent::session_meta::events::MetaEventPort;
use codeagent_plugin_session_management::codeagent::session_meta::store::{
    MetaStore, SqliteMetaStore,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::session::ForkMode;
use context_management_contracts::session::session_meta::{
    MetaChangeDecision, MetaChangePayload, MetaCreatePayload, MetaResumePayload,
    SessionMetaLifecycle, SessionMetaUpdatedPayload, SetSessionMetaParams,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    EntryBase, EntryInput, MetadataChangedEntry, MetadataEventSource,
};
use core_contracts::SessionId;
use serde_json::{Value, json};
use support::*;

const SOURCE: &str = "11111111-1111-4111-8111-111111111111";
const TARGET: &str = "22222222-2222-4222-8222-222222222222";

/// 记录内部 hook 与对外通知的事件端口；可按字段名让 `pre` hook 拦截。
#[derive(Default)]
struct FakeEventPort {
    pre: Mutex<Vec<String>>,
    creates: Mutex<Vec<SessionId>>,
    updated: Mutex<Vec<String>>,
    reject: Mutex<Option<String>>,
}

impl FakeEventPort {
    fn pre(&self) -> Vec<String> {
        self.pre.lock().unwrap().clone()
    }

    fn updated_names(&self) -> Vec<String> {
        let mut names = self.updated.lock().unwrap().clone();
        names.sort();
        names
    }

    /// 清掉准备阶段（写来源元数据等）留下的记录，只观察 `created` 之后的 hook 与通知。
    fn reset(&self) {
        self.pre.lock().unwrap().clear();
        self.creates.lock().unwrap().clear();
        self.updated.lock().unwrap().clear();
    }
}

impl MetaEventPort for FakeEventPort {
    fn change_pre<'a>(&'a self, payload: MetaChangePayload) -> BoxFuture<'a, MetaChangeDecision> {
        self.pre.lock().unwrap().push(payload.name.clone());
        let decision = match &*self.reject.lock().unwrap() {
            Some(name) if *name == payload.name => MetaChangeDecision::Reject {
                reason: "reserved".to_owned(),
            },
            _ => MetaChangeDecision::Allow,
        };
        Box::pin(async move { decision })
    }

    fn change_post<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _payload: MetaChangePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
        _payload: MetaCreatePayload,
    ) -> BoxFuture<'a, ()> {
        self.creates.lock().unwrap().push(session_id.clone());
        Box::pin(async {})
    }

    fn resume<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _payload: MetaResumePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn updated<'a>(
        &'a self,
        _session_id: &'a SessionId,
        payload: SessionMetaUpdatedPayload,
    ) -> BoxFuture<'a, ()> {
        let mut names = self.updated.lock().unwrap();
        for changed in payload.changed_entries {
            names.push(changed.name);
        }
        Box::pin(async {})
    }
}

struct Harness {
    backend: InMemoryBackend,
    transcript: Arc<TranscriptService>,
    port: Arc<FakeEventPort>,
    meta: SessionMeta,
}

fn harness() -> Harness {
    let backend = InMemoryBackend::new();
    let transcript = transcript_service(&backend);
    let store: Arc<dyn MetaStore> = Arc::new(SqliteMetaStore::open_in_memory().unwrap());
    let port = Arc::new(FakeEventPort::default());
    let meta = SessionMeta::new(transcript.clone(), store, port.clone());
    Harness {
        backend,
        transcript,
        port,
        meta,
    }
}

impl Harness {
    /// 登记一个有转录的会话并打开元数据门闩（生产路径里 create/open 成功后同步开门闩）。
    fn seed(&self, id: &str) {
        self.backend.seed(&SessionId::from(id), Vec::new());
        self.meta.session_opened(&SessionId::from(id));
    }

    fn params(&self, id: &str, plugin: &str, name: &str, value: Value) -> SetSessionMetaParams {
        SetSessionMetaParams {
            session_id: SessionId::from(id),
            plugin_name: plugin.to_owned(),
            name: name.to_owned(),
            value,
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        }
    }

    async fn set(&self, id: &str, plugin: &str, name: &str, value: Value) {
        self.meta
            .set(self.params(id, plugin, name, value))
            .await
            .unwrap();
    }

    async fn get(&self, id: &str, plugin: &str, name: &str) -> Option<Value> {
        self.meta
            .get(&SessionId::from(id), plugin, name)
            .await
            .unwrap()
    }

    /// 不经 session-meta、直接往转录追加一条 `MetadataChanged`（模拟来源会话在别的进程写入）。
    async fn append_fact(&self, id: &str, plugin: &str, name: &str, value: Value) {
        let entry = MetadataChangedEntry {
            base: EntryBase {
                session_id: id.to_owned(),
            },
            plugin_name: plugin.to_owned(),
            name: name.to_owned(),
            value: Some(value),
            deleted: false,
            source: MetadataEventSource::Set,
            metadata_projection_revision: 1,
            expected_metadata_projection_revision: None,
        };
        self.transcript
            .api
            .append_entry(
                &SessionId::from(id),
                EntryInput::MetadataChanged(entry),
                None,
                None,
            )
            .await
            .unwrap();
    }

    /// 分叉会话的 `created` 附带参数，与 `fork_session` 发布的一致。
    fn fork_params(&self, disable_persistence: bool) -> BTreeMap<String, Value> {
        ForkOrigin::new(SessionId::from(SOURCE), ForkMode::Clone, None).into_create_params(
            ForkRequestParams {
                title: None,
                disable_persistence,
                permission_mode: None,
            },
        )
    }

    async fn fork_created(&self, disable_persistence: bool) {
        self.port.reset();
        self.meta
            .on_session_created(
                &SessionId::from(TARGET),
                self.fork_params(disable_persistence),
            )
            .await;
    }

    /// 会话转录里 `MetadataChanged` 事实的 `(plugin_name, name)`，按追加顺序。
    fn facts(&self, id: &str) -> Vec<(String, String)> {
        self.backend
            .entries(&SessionId::from(id))
            .iter()
            .filter(|entry| {
                entry["type"] == "attachment"
                    && entry["subtype"]
                        .as_str()
                        .is_some_and(|subtype| subtype.starts_with("metadata-change/"))
            })
            .map(|entry| {
                (
                    entry["plugin_name"].as_str().unwrap_or("").to_owned(),
                    entry["name"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    }
}

/// 给来源会话写入三项元数据：`p/a`、`p/b`、`q/c`；新会话已经带有 `p/a`（转录复制带来的事实）。
async fn seed_source_with_three_keys(h: &Harness) {
    h.seed(SOURCE);
    h.seed(TARGET);
    h.set(SOURCE, "p", "a", json!(1)).await;
    h.set(SOURCE, "p", "b", json!(2)).await;
    h.set(SOURCE, "q", "c", json!(3)).await;
    h.set(TARGET, "p", "a", json!(7)).await;
}

#[tokio::test]
async fn a_fork_inherits_the_keys_the_new_session_is_missing() {
    let h = harness();
    seed_source_with_three_keys(&h).await;

    h.fork_created(false).await;

    // 缺失的键按来源当前值补齐；已有的键保持自己的值。
    assert_eq!(h.get(TARGET, "p", "a").await, Some(json!(7)));
    assert_eq!(h.get(TARGET, "p", "b").await, Some(json!(2)));
    assert_eq!(h.get(TARGET, "q", "c").await, Some(json!(3)));
    // 继承值是新会话自己的事实：恰好追加两条，不重写已有的 `p/a`（快照是无序表，追加顺序不定）。
    let mut facts = h.facts(TARGET);
    let inherited = facts.split_off(1);
    assert_eq!(facts, vec![("p".to_owned(), "a".to_owned())]);
    assert_eq!(
        {
            let mut inherited = inherited;
            inherited.sort();
            inherited
        },
        vec![
            ("p".to_owned(), "b".to_owned()),
            ("q".to_owned(), "c".to_owned()),
        ]
    );
    // 每个继承键走普通提交链路：pre hook 与对外 `session/updated` 各一次。
    let mut pre = h.port.pre();
    pre.sort();
    assert_eq!(pre, vec!["b".to_owned(), "c".to_owned()]);
    assert_eq!(h.port.updated_names(), vec!["b".to_owned(), "c".to_owned()]);
    // 初值 hook 在继承之后照常发布一次。
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
    // 来源会话全程只读。
    assert_eq!(h.facts(SOURCE).len(), 3);
}

#[tokio::test]
async fn inheritance_keeps_the_values_the_new_session_already_has() {
    let h = harness();
    h.seed(SOURCE);
    h.seed(TARGET);
    h.set(
        SOURCE,
        "session-meta-title",
        "custom_title",
        json!("原会话"),
    )
    .await;
    // 分叉请求给出的自定义标题先于继承落到新会话。
    h.set(TARGET, "session-meta-title", "custom_title", json!("分叉"))
        .await;

    h.fork_created(false).await;

    assert_eq!(
        h.get(TARGET, "session-meta-title", "custom_title").await,
        Some(json!("分叉"))
    );
    assert!(h.port.pre().is_empty(), "没有缺失的键就不发生写入");
    assert!(h.port.updated_names().is_empty());
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
}

#[tokio::test]
async fn a_key_rejected_by_the_pre_hook_is_skipped_and_the_rest_is_inherited() {
    let h = harness();
    seed_source_with_three_keys(&h).await;
    *h.port.reject.lock().unwrap() = Some("b".to_owned());

    h.fork_created(false).await;

    assert_eq!(h.get(TARGET, "p", "b").await, None);
    assert_eq!(h.get(TARGET, "q", "c").await, Some(json!(3)));
    assert_eq!(h.port.updated_names(), vec!["c".to_owned()]);
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
}

#[tokio::test]
async fn an_unreadable_source_does_not_block_the_create_hook() {
    let h = harness();
    h.seed(TARGET);
    // 来源会话在本进程没有打开（没有内存投影），读取它的转录又失败：来源快照不可读。
    h.backend.seed(&SessionId::from(SOURCE), Vec::new());
    h.append_fact(SOURCE, "p", "b", json!(2)).await;
    h.backend.fail_reads(true);

    h.fork_created(false).await;
    // 读取恢复后才能核对目标会话；继承阶段没有发生过写入。
    h.backend.fail_reads(false);

    assert_eq!(h.get(TARGET, "p", "b").await, None);
    assert!(h.port.pre().is_empty());
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
}

#[tokio::test]
async fn an_in_memory_fork_inherits_nothing_and_still_runs_the_create_hook() {
    let h = harness();
    seed_source_with_three_keys(&h).await;
    let reads_before = h.backend.read_calls().len();

    h.fork_created(true).await;

    // 不落盘会话没有转录：既不读来源，也不尝试写入。
    assert_eq!(h.backend.read_calls().len(), reads_before);
    assert!(h.port.pre().is_empty());
    assert!(h.port.updated_names().is_empty());
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
}

#[tokio::test]
async fn a_failing_write_on_the_new_session_stops_the_inheritance() {
    let h = harness();
    seed_source_with_three_keys(&h).await;
    h.backend.fail_append(true);

    h.fork_created(false).await;

    // 首个写入失败后不再逐键尝试；初值 hook 照常发布。
    assert_eq!(h.port.pre().len(), 1);
    assert!(h.port.updated_names().is_empty());
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
}

#[tokio::test]
async fn a_plain_creation_does_not_inherit() {
    let h = harness();
    seed_source_with_three_keys(&h).await;
    let before = h.facts(TARGET);
    h.port.reset();

    h.meta
        .on_session_created(&SessionId::from(TARGET), BTreeMap::new())
        .await;

    assert_eq!(h.facts(TARGET), before);
    assert_eq!(h.get(TARGET, "p", "b").await, None);
    assert!(h.port.pre().is_empty());
    assert_eq!(
        *h.port.creates.lock().unwrap(),
        vec![SessionId::from(TARGET)]
    );
}
