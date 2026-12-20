//! 会话显示事实的登记表：给关闭/删除与消息事件的信封外层标签供应状态依赖的事实。
//!
//! 旧闭包投影时代这些事实养在通知投影里；投影迁注册器形态后，读侧翻译是纯函数，
//! 拿不到跨事件状态，改由发射侧在构造信封前查这本登记表，把标题、创建时刻、目录、
//! 父消息写进外层标签（`context-management-contracts` 的 `session_facts_tags` /
//! `message_facts_tags`）。登记的入口：
//!
//! - 会话创建/恢复：`SessionEventSink` 在发射前登记（目录、创建时刻、父子关系、请求标题）；
//! - 标题变更：`session-meta` 的 [`SessionMetaUpdatedEvent`](crate::codeagent::session_meta::SessionMetaUpdatedEvent)
//!   观察器在 `public_events::register` 挂监听喂数据；
//! - 消息归属：`SessionEventSink::message_created` 发射前记下最近一条用户消息，
//!   之后的助手消息以它为父消息。

use context_management_contracts::session::session::SessionCreatedPayload;
use context_management_contracts::session::session::SessionStateRestoredPayload;
use context_management_contracts::session::session_meta::SessionMetaUpdatedPayload;
use context_management_contracts::session::{MessageId, ParentType};
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// 没有任何标题来源时的会话标题，与会话查询的标题回退链终点一致。
pub(crate) const DEFAULT_TITLE: &str = "(session)";

/// 关闭后保留会话显示信息的时长。
///
/// 删除请求在同一个调用里先关闭会话、再移除数据、最后发布 `session-management/session/next/deleted`，所以关闭后不
/// 立即丢弃显示信息。超过窗口的关闭会话在下一次登记或关闭时清理，避免长时间运行后无限积累。
const CLOSED_SESSION_RETENTION: Duration = Duration::from_secs(60);

/// 组装会话信息所需的登记数据。
#[derive(Clone, Default)]
pub(crate) struct SessionFacts {
    pub directory: String,
    pub created_at: f64,
    /// 父会话；`None` 是普通主会话，或本代次内还没有拿到事实。
    pub parent_session_id: Option<String>,
    /// 父子关系形态；`Some(Root)` 表示确认没有父会话，缺省不写进 `info`。
    pub parent_type: Option<ParentType>,
}

#[derive(Clone, Default)]
struct SessionEntry {
    cwd: PathBuf,
    /// 父会话；`None` 是普通主会话。
    parent_session_id: Option<String>,
    /// 父子关系形态：创建/恢复事件给出，之后的 `session.updated` 沿用这份事实。
    parent_type: Option<ParentType>,
    /// 最近一次对外发布的显示标题；关闭/删除通知用它补齐 `info.title`。
    title: Option<String>,
    /// 创建时刻，Unix 毫秒。
    created_at: f64,
    /// 关闭时刻；`None` 表示会话仍打开。
    closed_at: Option<Instant>,
    /// 该会话最近一条用户消息的 ID；之后的助手消息以它为父消息。
    last_user_message_id: Option<String>,
}

impl SessionEntry {
    fn expired(&self) -> bool {
        self.closed_at
            .is_some_and(|closed_at| closed_at.elapsed() >= CLOSED_SESSION_RETENTION)
    }
}

/// 跨事件的会话显示事实登记表；`SessionEventSink` 与标题观察器共享一份。
#[derive(Default)]
pub(crate) struct SessionFactsCache(Mutex<HashMap<String, SessionEntry>>);

impl SessionFactsCache {
    pub(crate) fn new() -> Arc<Self> {
        Arc::default()
    }

    fn get(&self, session_id: &str) -> Option<SessionEntry> {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            sessions.get(session_id).cloned()
        })
    }

    fn insert(&self, session_id: &str, session: SessionEntry) {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            sessions.insert(session_id.to_owned(), session);
        });
    }

    pub(crate) fn close(&self, session_id: &str) {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            if let Some(session) = sessions.get_mut(session_id) {
                session.closed_at = Some(Instant::now());
            }
        });
    }

    pub(crate) fn remove(&self, session_id: &str) {
        self.with(|sessions| {
            sessions.remove(session_id);
        });
    }

    pub(crate) fn note_user_message(&self, session_id: &str, message_id: &str) {
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.last_user_message_id = Some(message_id.to_owned());
            }
        });
    }

    /// 工作目录切换：只更新已登记会话的目录，关闭 / 删除通知的显示标签随之更新。
    pub(crate) fn set_directory(&self, session_id: &str, directory: &std::path::Path) {
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.cwd = directory.to_path_buf();
            }
        });
    }

    /// 助手消息的父消息：开始这一轮的用户输入或工具结果。
    pub(crate) fn parent_for_assistant(&self, session_id: &str) -> Option<String> {
        self.get(session_id)?.last_user_message_id
    }

    pub(crate) fn facts(&self, session_id: &str) -> Option<SessionFacts> {
        self.get(session_id).map(|session| SessionFacts {
            directory: session.cwd.to_string_lossy().into_owned(),
            created_at: session.created_at,
            parent_session_id: session.parent_session_id,
            parent_type: session.parent_type,
        })
    }

    /// 最近一次对外发布的显示标题；会话没登记过时没有标题。
    pub(crate) fn title(&self, session_id: &str) -> Option<String> {
        self.get(session_id)?.title
    }

    /// 记下本次对外发布的显示标题，供关闭/删除通知补齐 `info`。
    fn set_title(&self, session_id: &str, title: &str) {
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.title = Some(title.to_owned());
            }
        });
    }

    fn with<R>(&self, update: impl FnOnce(&mut HashMap<String, SessionEntry>) -> R) -> R {
        update(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

/// 创建会话的请求里的 `title`：是非空字符串时有效。
pub(crate) fn requested_title(
    params: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Option<String> {
    match params.get("title") {
        Some(serde_json::Value::String(title)) if !title.trim().is_empty() => Some(title.clone()),
        _ => None,
    }
}

/// 登记一次会话创建：目录、父子关系与请求标题。
pub(crate) fn record_created(
    cache: &SessionFactsCache,
    envelope: &EventEnvelope<SessionCreatedPayload>,
) {
    let session_id = envelope.session_id();
    let payload = &envelope.properties;
    cache.insert(
        session_id.as_str(),
        SessionEntry {
            cwd: payload.cwd.clone(),
            parent_session_id: payload
                .parent_session_id
                .as_ref()
                .map(|parent| parent.as_str().to_owned()),
            parent_type: Some(payload.parent_type),
            created_at: now_ms(),
            ..Default::default()
        },
    );
    // 标题取创建请求里的 `title`，没有给出时用默认标题；随后的标题变更由
    // `session.updated` 通知。
    let title = requested_title(&payload.params).unwrap_or_else(|| DEFAULT_TITLE.to_owned());
    cache.set_title(session_id.as_str(), &title);
}

/// 登记一次会话恢复：目录、创建时刻（转录缺失时取登记时刻）与父子关系。
pub(crate) fn record_restored(
    cache: &SessionFactsCache,
    envelope: &EventEnvelope<SessionStateRestoredPayload>,
) {
    let payload = &envelope.properties;
    // 新登记的时刻：转录没有可靠的创建时间时取当前时刻。
    let created_at = payload
        .created_at
        .filter(|created_at| *created_at > 0)
        .map(|created_at| created_at as f64)
        .unwrap_or_else(now_ms);
    cache.insert(
        envelope.session_id().as_str(),
        SessionEntry {
            cwd: payload.cwd.clone(),
            parent_session_id: payload
                .parent_session_id
                .as_ref()
                .map(|parent| parent.as_str().to_owned()),
            parent_type: payload.parent_type,
            created_at,
            ..Default::default()
        },
    );
}

/// 标题观察器：`session-meta` 的元数据更新到达时刷新登记表的显示标题。
pub(crate) fn observe_meta_title(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    cache: Arc<SessionFactsCache>,
) -> std::io::Result<()> {
    use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
    use cordis_plugin_sdk::ListenerOptions;
    let title_cache = cache;
    ctx.on(
        cordis_plugin_sdk::Listener::<SessionMetaUpdatedEvent>::observer(
            move |_, envelope: EventEnvelope<SessionMetaUpdatedPayload>| {
                let cache = Arc::clone(&title_cache);
                async move {
                    cache.set_title(envelope.session_id().as_str(), &envelope.properties.title);
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()),
    )
    .map(|_| ())
    .map_err(std::io::Error::other)
}

/// 目录观察器：`session/cwd_change` 同步刷新登记表的目录，关闭 / 删除通知据此带出新目录。
pub(crate) fn observe_cwd_changes(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    cache: Arc<SessionFactsCache>,
) -> std::io::Result<()> {
    use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
    use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
    use cordis_plugin_sdk::ListenerOptions;
    ctx.on(
        cordis_plugin_sdk::Listener::<SessionCwdChangeEvent>::observer_sync(
            move |_, envelope: EventEnvelope<SessionCwdChangePayload>| {
                cache.set_directory(
                    envelope.session_id().as_str(),
                    envelope.properties.directory.as_path(),
                );
                Ok(())
            },
        )
        .options(ListenerOptions::global()),
    )
    .map(|_| ())
    .map_err(std::io::Error::other)
}

/// 当前时刻，Unix 毫秒。
pub(crate) fn now_ms() -> f64 {
    let now = chrono::Utc::now();
    now.timestamp() as f64 * 1000.0 + f64::from(now.timestamp_subsec_nanos()) / 1e6
}

/// 把登记表事实转成信封外层标签：目录、创建时刻、标题、父子关系；缺省的事实不写标签。
///
/// 父子关系是登记表视角的最后一份事实：关闭载荷自己带父子关系时以载荷为准，
/// 没带（`None`）时读侧退回这里的标签。
pub(crate) fn session_display_tags(
    cache: &SessionFactsCache,
    session_id: &SessionId,
) -> std::collections::BTreeMap<String, String> {
    use context_management_contracts::session_facts_tags;
    let mut tags = std::collections::BTreeMap::new();
    if let Some(facts) = cache.facts(session_id.as_str()) {
        tags.insert(session_facts_tags::DIRECTORY.to_owned(), facts.directory);
        tags.insert(
            session_facts_tags::CREATED_AT.to_owned(),
            format!("{}", facts.created_at as u64),
        );
        if let Some(parent) = facts.parent_session_id {
            tags.insert(session_facts_tags::PARENT_SESSION_ID.to_owned(), parent);
        }
        if let Some(parent_type) = facts.parent_type {
            if let Some(text) = parent_type_text(parent_type) {
                tags.insert(session_facts_tags::PARENT_TYPE.to_owned(), text);
            }
        }
    }
    if let Some(title) = cache.title(session_id.as_str()) {
        tags.insert(session_facts_tags::TITLE.to_owned(), title);
    }
    tags
}

/// 父子关系形态的序列化取值（与载荷上 `ParentType` 的 serde 形态一致）。
fn parent_type_text(parent_type: ParentType) -> Option<String> {
    serde_json::to_value(parent_type)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
}
