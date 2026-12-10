//! 会话元数据的假服务：`FakeSessionMeta` 实现 `SessionMetaApi` 与 `SessionMetaLifecycle`。
//!
//! 假件只保存投影，不模拟转录事件。它回答的是 goal 关心的四个问题：某个键上写入了什么、
//! 写入之后读回来的是不是同一个值、会话关闭时写入是否被拒、变更前置 hook 拦截时写入是否被拒。
//!
//! 假件可 `Clone`，克隆共享同一份状态：一份交给 `SessionMetaService`，另一份留给用例断言。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangedEntry, MetaError, MetaKey,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SessionMetaLifecycle,
    SetSessionMetaParams,
};
use context_management_contracts::transcript::transcript::MetadataEventSource;
use context_management_contracts::{BoxFuture, SessionId};
use serde_json::Value;

/// 会话元数据替身：会话标识 →（`(plugin_name, name)` → 值）。
#[derive(Clone, Default)]
pub struct FakeSessionMeta {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<MetaState>,
}

/// 替身的共享状态。
#[derive(Default)]
struct MetaState {
    /// 每个会话的元数据投影。
    metas: Mutex<HashMap<SessionId, HashMap<MetaKey, Value>>>,
    /// 为真时写入一律返回 `MetaError::Rejected`：模拟变更前置 hook 拦截了这次写入。
    refuse_writes: AtomicBool,
    /// 为真时写入一律返回 `MetaError::NotActive`：模拟会话已关闭。
    closed: AtomicBool,
    /// 下一次写入之后，用来替换刚写入的值；用一次就清空。
    overwrite: Mutex<Option<Value>>,
    /// 每个会话里被删除过的键，用例据此断言“有没有做删除”。
    deleted: Mutex<HashMap<SessionId, Vec<MetaKey>>>,
    /// 成功写入的次数：被拦截或会话已关闭的写入不计。
    writes: std::sync::atomic::AtomicU64,
}

impl FakeSessionMeta {
    /// 构造一个允许写入的空替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预置一个目标，写到键 `("goal", "thread_goal")`。
    pub fn with_goal(self, goal: &Value) -> Self {
        self.insert("goal", "thread_goal", goal.clone());
        self
    }

    /// 读键 `(plugin, name)` 在会话 `s` 上的值；没有写过时返回 `None`。
    pub fn value(&self, plugin: &str, name: &str) -> Option<Value> {
        self.value_of(&SessionId::from("s"), plugin, name)
    }

    /// 读键 `(plugin, name)` 在指定会话上的值；没有写过时返回 `None`。
    pub fn value_of(&self, session: &SessionId, plugin: &str, name: &str) -> Option<Value> {
        self.with_metas(|metas| {
            metas
                .get(session)
                .and_then(|session| session.get(&(plugin.to_owned(), name.to_owned())))
                .cloned()
        })
    }

    /// 键 `(plugin, name)` 在会话 `s` 上有没有被删除过（键不存在时的删除也算）。
    pub fn was_deleted(&self, plugin: &str, name: &str) -> bool {
        self.state
            .deleted
            .lock()
            .expect("the fake metadata lock is not poisoned")
            .get(&SessionId::from("s"))
            .is_some_and(|keys| keys.contains(&(plugin.to_owned(), name.to_owned())))
    }

    /// 成功写入的次数：被拦截或会话已关闭的写入不计，删除也不计。
    pub fn writes(&self) -> u64 {
        self.state.writes.load(Ordering::SeqCst)
    }

    /// 预置一项元数据，写到会话 `s`。预置不是写入，不计入 [`Self::writes`]。
    pub fn insert(&self, plugin: &str, name: &str, value: Value) {
        self.with_metas(|metas| {
            metas
                .entry(SessionId::from("s"))
                .or_default()
                .insert((plugin.to_owned(), name.to_owned()), value);
        });
    }

    /// 之后的 `set_session_meta` 返回 `MetaError::Rejected`。
    pub fn refuse_writes(&self) {
        self.state.refuse_writes.store(true, Ordering::SeqCst);
    }

    /// 之后的写入返回 `MetaError::NotActive`：模拟会话已关闭。读取不受影响。
    pub fn close(&self) {
        self.state.closed.store(true, Ordering::SeqCst);
    }

    /// 下一次写入之后，把刚写入的那个键改成 `value`，用来模拟“被别人覆盖”。
    pub fn overwrite_on_next_write(&self, value: Value) {
        *self
            .state
            .overwrite
            .lock()
            .expect("the fake metadata lock is not poisoned") = Some(value);
    }

    /// 在锁内读改写全部投影。
    fn with_metas<R>(
        &self,
        update: impl FnOnce(&mut HashMap<SessionId, HashMap<MetaKey, Value>>) -> R,
    ) -> R {
        update(
            &mut self
                .state
                .metas
                .lock()
                .expect("the fake metadata lock is not poisoned"),
        )
    }

    /// 写入不被接受时的错误：会话已关闭优先于被拒绝，两种都没有时返回 `None`。
    fn write_refusal(&self, session_id: &SessionId, name: &str) -> Option<MetaError> {
        if self.state.closed.load(Ordering::SeqCst) {
            Some(MetaError::NotActive {
                session_id: session_id.to_string(),
            })
        } else if self.state.refuse_writes.load(Ordering::SeqCst) {
            Some(MetaError::Rejected {
                plugin_name: String::new(),
                name: name.to_owned(),
                reason: "the fake metadata store was scripted to refuse this write".to_owned(),
            })
        } else {
            None
        }
    }

    /// 构造一份回执。
    ///
    /// 这是不加锁的纯函数：调用方在持锁的闭包里取好快照再调用它。在持锁的闭包里再取一次锁会
    /// 让任务卡在自己的锁上。
    fn receipt(
        session_id: &SessionId,
        key: &MetaKey,
        value: Option<MetaValue>,
        source: MetadataEventSource,
        snapshot: MetaSnapshot,
    ) -> MetaReceipt {
        // 假件没有转录，修订号只用快照里的键数充当一个值。
        let revision = snapshot.len() as u64;
        MetaReceipt {
            session_id: session_id.clone(),
            transcript_revision: revision,
            metadata_projection_revision: revision,
            projection_version: META_PROJECTION_VERSION,
            changed_entries: vec![MetaChangedEntry {
                plugin_name: key.0.clone(),
                name: key.1.clone(),
                value,
                source,
                transcript_revision: revision,
                metadata_projection_revision: revision,
            }],
            effective_snapshot: snapshot,
        }
    }
}

impl SessionMetaApi for FakeSessionMeta {
    /// 写入一项元数据。被拦截或会话已关闭时不写入；脚本了覆盖时，写入之后换成另一个值。
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            if let Some(error) = self.write_refusal(&params.session_id, &params.name) {
                return Err(error);
            }
            let key = (params.plugin_name.clone(), params.name.clone());
            let stored = self
                .state
                .overwrite
                .lock()
                .expect("the fake metadata lock is not poisoned")
                .take()
                .unwrap_or_else(|| params.value.clone());
            let written = params.value.clone();
            let snapshot = self.with_metas(|metas| {
                let session = metas.entry(params.session_id.clone()).or_default();
                session.insert(key.clone(), stored);
                session.clone()
            });
            self.state.writes.fetch_add(1, Ordering::SeqCst);
            Ok(Self::receipt(
                &params.session_id,
                &key,
                Some(written),
                MetadataEventSource::Set,
                snapshot,
            ))
        })
    }

    /// 读一项元数据；字段不存在时返回 `None`。
    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(async move { Ok(self.value_of(session_id, plugin_name, name)) })
    }

    /// 读整个会话的元数据快照；没有记录时是空映射。
    fn get_session_metas<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        Box::pin(async move {
            Ok(self.with_metas(|metas| metas.get(session_id).cloned().unwrap_or_default()))
        })
    }

    /// 删除一项元数据。被拦截或会话已关闭时不删除；键不存在时同样返回回执。
    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            if let Some(error) = self.write_refusal(&params.session_id, &params.name) {
                return Err(error);
            }
            let key = (params.plugin_name, params.name);
            self.state
                .deleted
                .lock()
                .expect("the fake metadata lock is not poisoned")
                .entry(params.session_id.clone())
                .or_default()
                .push(key.clone());
            let snapshot = self.with_metas(|metas| {
                let session = metas.entry(params.session_id.clone()).or_default();
                session.remove(&key);
                session.clone()
            });
            Ok(Self::receipt(
                &params.session_id,
                &key,
                None,
                MetadataEventSource::Delete,
                snapshot,
            ))
        })
    }

    /// 删除一个会话的全部元数据。
    fn delete_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move {
            self.with_metas(|metas| metas.remove(session_id));
            Ok(())
        })
    }
}

impl SessionMetaLifecycle for FakeSessionMeta {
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
