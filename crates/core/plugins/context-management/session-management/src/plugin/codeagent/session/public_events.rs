//! 会话管理插件发布的会话与上下文事件的公开投影。
//!
//! 事件都由本插件发出（会话生命周期与消息事件来自本组件，元数据、压缩、文件历史与用量
//! 事件来自同一 crate 内的其它组件）。投影分两类：
//!
//! - **已迁统一入口**（回退、文件历史、元数据增量、上下文用量、压缩边界、压缩开始/增量/
//!   终态、复读检测）：按注册器形态登记——登记即声明发送范围（实例级），路由由信封外层
//!   推导，载荷原样落账；对外的字段整形与事件名翻译全部在读侧的 conversions 表完成
//!   （`sdk-integration/…/conversions/session_management.rs`）。发射侧负责把信封可见性设为
//!   对外，并把状态依赖的事实（会话目录、父会话）在构造信封前取好写进外层标签。
//! - **仍走旧闭包**（会话创建/关闭/删除、消息创建/更新/移除、压缩提交）：事件载荷定义在
//!   外部契约仓且尚未提供 serde 序列化，统一入口的载荷擦除做不了；待外部仓补齐后按同
//!   一配方迁移。闭包继续维护 `session.created` / `session.updated` / `session.deleted`
//!   所需的会话登记事实与助手消息的父消息（元数据标题经一个不发布的观察器喂养）。

use context_management_contracts::context::context_usage::ContextUsageEvent;
use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
use context_management_contracts::session::service::session_revert::events::{
    MessageRemovedEvent, SessionRevertedEvent,
};
use context_management_contracts::session::session_revert::events::MessageRemovedPayload;
use context_management_contracts::session::service::{
    MessageCreatedEvent, SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent,
    SessionStateRestoredEvent,
};
use context_management_contracts::session::{Message, MessageBlock, MessageExt, ParentType};
use context_management_contracts::session_management::compact::{CompactTrigger, SessionCompacted};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
    SessionCompactedEvent,
};
use context_management_contracts::session_slug;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventDelivery, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};


/// 没有任何标题来源时的会话标题，与会话查询的标题回退链终点一致。
const DEFAULT_TITLE: &str = "(session)";

/// 没有多项目概念时的项目标识，与会话查询返回的 `projectID` 一致。
const PROJECT_ID: &str = "default";

/// 关闭后保留会话显示信息的时长。
///
/// 删除请求在同一个调用里先关闭会话、再移除数据、最后发布 `session-management/session/next/deleted`，所以关闭后不
/// 立即丢弃显示信息。超过窗口的关闭会话在下一次登记或关闭时清理，避免长时间运行后无限积累。
const CLOSED_SESSION_RETENTION: Duration = Duration::from_secs(60);

/// 在插件激活时登记本插件的会话与上下文投影；传输适配器缺席时由调用方跳过。
pub(super) fn register(
    context: &PluginRunContext,
    registry: &PublicEventMappingService,
) -> std::io::Result<()> {
    registry.register(context, mappings())
}

/// 组装会话信息所需的登记数据。
struct SessionFacts {
    directory: String,
    created_at: f64,
    updated_at: f64,
    /// 父会话；`None` 是普通主会话，或本代次内还没有拿到事实。
    parent_session_id: Option<String>,
    /// 父子关系形态；`Some(Root)` 表示确认没有父会话，缺省不写进 `info`。
    parent_type: Option<ParentType>,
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

#[derive(Default)]
struct SessionFactsCache(Mutex<HashMap<String, SessionEntry>>);

impl SessionFactsCache {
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

    fn close(&self, session_id: &str) {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            if let Some(session) = sessions.get_mut(session_id) {
                session.closed_at = Some(Instant::now());
            }
        });
    }

    fn remove(&self, session_id: &str) {
        self.with(|sessions| {
            sessions.remove(session_id);
        });
    }

    fn note_user_message(&self, session_id: &str, message_id: &str) {
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.last_user_message_id = Some(message_id.to_owned());
            }
        });
    }

    fn parent_for_assistant(&self, session_id: &str) -> Option<String> {
        self.get(session_id)?.last_user_message_id
    }

    fn facts(&self, session_id: &str) -> Option<SessionFacts> {
        self.get(session_id).map(|session| SessionFacts {
            directory: session.cwd.to_string_lossy().into_owned(),
            created_at: session.created_at,
            updated_at: now_ms(),
            parent_session_id: session.parent_session_id,
            parent_type: session.parent_type,
        })
    }

    /// 最近一次对外发布的显示标题；会话没登记过时没有标题。
    fn title(&self, session_id: &str) -> Option<String> {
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

fn mappings() -> Vec<ErasedMapping> {
    let sessions = Arc::new(SessionFactsCache::default());
    let created = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<SessionCreatedEvent>::new(
            "session_created",
            &["session.created"],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                sessions.insert(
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
                let title =
                    requested_title(&payload.params).unwrap_or_else(|| DEFAULT_TITLE.to_owned());
                sessions.set_title(session_id.as_str(), &title);
                let session_facts = sessions.facts(session_id.as_str())?;
                Some(Notification {
                    event_type: "session.created",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": session_id.as_str(),
                        "info": session_info(session_id.as_str(), &session_facts, &title),
                    }),
                })
            },
        )
        .into()
    };
    let restored = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<SessionStateRestoredEvent>::new(
            "session_state_restored",
            &[],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                // 恢复已有会话不是新建，不产生对外通知；记下它的工作目录和创建时刻。
                // 新登记的时刻：转录没有可靠的创建时间时取当前时刻。
                let created_at = payload
                    .created_at
                    .filter(|created_at| *created_at > 0)
                    .map(|created_at| created_at as f64)
                    .unwrap_or_else(now_ms);
                sessions.insert(
                    session_id.as_str(),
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
                None
            },
        )
        .into()
    };
    let closed = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<SessionClosedEvent>::new(
            "session_closed",
            &["session.deleted"],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                let session_id = session_id.as_str();
                // 关闭后会话不再可用：对外沿用 `session.deleted`，兼容既有客户端。
                // 载荷按契约带完整 `info`：客户端按类型解码，缺字段会整条丢弃这个事件。
                let notification = Notification {
                    event_type: "session.deleted",
                    scope: NotificationScope::Session {
                        session_id: session_id.to_owned(),
                    },
                    parent_session_id: None,
                    payload: session_deleted_payload(
                        session_id,
                        sessions.facts(session_id),
                        payload.cwd.as_deref(),
                        sessions.title(session_id).as_deref(),
                        payload.parent_session_id.as_ref(),
                        payload.parent_type,
                    ),
                };
                // 保留显示缓存供紧接着的 session/next/deleted 使用，不改变业务 Scope 绑定。
                sessions.close(session_id);
                Some(notification)
            },
        )
        .into()
    };
    let deleted = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<SessionDeletedEvent>::new(
            "session_deleted",
            &["session.next.deleted"],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                // 删除通知构造完再丢弃显示缓存；真实 Scope 释放仍由业务负责。
                let notification = Notification {
                    event_type: "session.next.deleted",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": session_id.as_str() }),
                };
                sessions.remove(session_id.as_str());
                Some(notification)
            },
        )
        .into()
    };
    // 追加成功发 `message.created`：消息内容由随后的 `message.part.*` 事件携带。
    let message_created = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<MessageCreatedEvent>::many(
            "message_created",
            &["message.created", "message.part.updated"],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                created_notifications(&sessions, session_id.as_str(), &payload.message)
            },
        )
        .into()
    };
    // 会话写入产生的 `message.updated`：与 `message.created` 一样带父消息 ID，客户端据此把回复归到一轮。
    let message_updated = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<MessageCreatedEvent>::new(
            "message_body_updated",
            &["message.updated"],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                let session_id = session_id.as_str();
                let parent_id = matches!(payload.message, Message::Assistant(_))
                    .then(|| sessions.parent_for_assistant(session_id))
                    .flatten();
                let mut notification_payload = serde_json::json!({ "sessionID": session_id });
                notification_payload["info"] =
                    message_body_info(&payload.message, session_id, parent_id.as_deref())?;
                Some(Notification {
                    event_type: "message.updated",
                    scope: NotificationScope::Session {
                        session_id: session_id.to_owned(),
                    },
                    parent_session_id: None,
                    payload: notification_payload,
                })
            },
        )
        .into()
    };
    let message_removed = {
        EventMapping::<MessageRemovedEvent>::new(
            "message_removed",
            &["message.removed"],
            EventVisibility::Workspace,
            move |envelope: &EventEnvelope<MessageRemovedPayload>| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                let message = payload.info.as_ref().map(|info| &info.message);
                let session_id = session_id.as_str();
                let mut notification_payload = serde_json::json!({ "sessionID": session_id });
                if let Some(message) = message {
                    // system 角色没有可表达的消息头；删除通知仍应保留 sessionID/messageID，
                    // 不能因为可选的 info 转换失败而丢掉整条通知。
                    if let Some(info) = message_info(message, session_id, None) {
                        notification_payload["info"] = info;
                    }
                }
                notification_payload["messageID"] =
                    serde_json::json!(payload.message_id.0.as_str());
                Some(Notification {
                    event_type: "message.removed",
                    scope: NotificationScope::Session {
                        session_id: session_id.to_owned(),
                    },
                    parent_session_id: None,
                    payload: notification_payload,
                })
            },
        )
        .into()
    };
    let session_compacted = EventMapping::<SessionCompactedEvent>::new(
        "session_compacted",
        &["session.compacted"],
        EventVisibility::Workspace,
        move |envelope: &EventEnvelope<SessionCompacted>| {
            let session_id = envelope.session_id();
            let payload = &envelope.properties;
            Some(Notification {
                event_type: "session.compacted",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::json!({
                    // core-wire 的 `session.compacted` 只认这些字段（deny_unknown_fields）；
                    // 其余统计项都是可选的，没有就不写。
                    "sessionID": session_id.as_str(),
                    "trigger": match payload.trigger {
                        CompactTrigger::Manual => "manual",
                        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                    },
                }),
            })
        },
    )
    .into();
    // 元数据变更的标题观察器：`session.updated` 的增量已迁统一入口（信封由 session-meta
    // 构造），这里只收集不发布——把显示标题记进登记表，供关闭/删除通知补齐 `info.title`。
    let meta_title = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<SessionMetaUpdatedEvent>::new(
            "session_meta_title",
            &[],
            EventVisibility::Workspace,
            move |envelope| {
                sessions.set_title(envelope.session_id().as_str(), &envelope.properties.title);
                None
            },
        )
        .into()
    };
    // 已迁统一入口的注册器登记：会话回退、文件历史、元数据增量、上下文用量、压缩边界、
    // 压缩开始/增量/终态。登记即声明发送范围（实例级）；载荷原样落账，对外整形在读侧。
    let reverted =
        EventMapping::<SessionRevertedEvent>::envelope_typed(EventDelivery::Instance).into();
    let file_history_updated =
        EventMapping::<FileHistoryUpdatedEvent>::envelope_typed(EventDelivery::Instance).into();
    let meta_updated =
        EventMapping::<SessionMetaUpdatedEvent>::envelope_typed(EventDelivery::Instance).into();
    let context_usage =
        EventMapping::<ContextUsageEvent>::envelope_typed(EventDelivery::Instance).into();
    let compact_boundary =
        EventMapping::<CompactBoundaryEvent>::envelope_typed(EventDelivery::Instance).into();
    let compaction_ended =
        EventMapping::<CompactionEndedEvent>::envelope_typed(EventDelivery::Instance).into();
    let compaction_started =
        EventMapping::<CompactionStartedEvent>::envelope_typed(EventDelivery::Instance).into();
    let compaction_delta =
        EventMapping::<CompactionDeltaEvent>::envelope_typed(EventDelivery::Instance).into();
    vec![
        created,
        restored,
        closed,
        deleted,
        message_created,
        message_updated,
        message_removed,
        session_compacted,
        meta_title,
        reverted,
        file_history_updated,
        meta_updated,
        context_usage,
        compact_boundary,
        compaction_ended,
        compaction_started,
        compaction_delta,
    ]
}

/// 创建会话的请求里的 `title`：是非空字符串时有效。
fn requested_title(
    params: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Option<String> {
    match params.get("title") {
        Some(serde_json::Value::String(title)) if !title.trim().is_empty() => Some(title.clone()),
        _ => None,
    }
}

/// `session.deleted` 的载荷。
///
/// 契约要求 `info` 是完整的会话结构：客户端按它解码，缺字段会连整个事件一起丢弃（删除就
/// 感知不到）。会话此刻可能不在本代次的登记表里（服务重启后还没打开过），因此用关闭载荷
/// 带回的 `cwd` 兜底，标题缺省用 [`DEFAULT_TITLE`]。
fn session_deleted_payload(
    session_id: &str,
    facts: Option<SessionFacts>,
    cwd: Option<&Path>,
    title: Option<&str>,
    parent_session_id: Option<&context_management_contracts::SessionId>,
    parent_type: Option<ParentType>,
) -> serde_json::Value {
    let title = title
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(DEFAULT_TITLE);
    let mut facts = facts.unwrap_or_else(|| SessionFacts {
        directory: cwd
            .map(|cwd| cwd.to_string_lossy().into_owned())
            .unwrap_or_default(),
        created_at: now_ms(),
        updated_at: now_ms(),
        parent_session_id: None,
        parent_type: None,
    });
    // 关闭事件自带的父子关系是发布方确认的事实：缓存可能是重启后补登记的，父会话未必还在。
    if let Some(parent) = parent_session_id {
        facts.parent_session_id = Some(parent.as_str().to_owned());
    }
    if parent_type.is_some() {
        facts.parent_type = parent_type;
    }
    serde_json::json!({
        "sessionID": session_id,
        "info": session_info(session_id, &facts, title),
    })
}

/// `session.created` 与 `session.deleted` 的 `info`：`core-wire` 定义的会话结构。
///
/// `title` 是事件的发布方解析好的显示标题。`core-wire` 要求必填、而会话没有对应数据的字段取
/// 固定值：`slug` 是会话 ID 派生的短标识（[`session_slug`]），`version` 是本程序的版本号。
/// `session.updated` 的元数据增量已迁统一入口：metadata 与顶层镜像由读侧翻译。
fn session_info(session_id: &str, facts: &SessionFacts, title: &str) -> serde_json::Value {
    let mut info = serde_json::json!({
        "id": session_id,
        "slug": session_slug(session_id),
        "projectID": PROJECT_ID,
        "directory": facts.directory,
        "title": title,
        "version": env!("CARGO_PKG_VERSION"),
        "time": {
            "created": facts.created_at,
            "updated": facts.updated_at,
        },
    });
    // `core-wire` 的 `Session` 里父会话是声明的可选字段：有事实就写，没有就不写（不输出 null）。
    // 形态只在有父会话时才有信息量：`Root` 已经由缺省的 `parentID` 表达。
    if let Some(parent) = &facts.parent_session_id {
        info["parentID"] = serde_json::json!(parent);
        if let Some(parent_type) = facts.parent_type
            && parent_type != ParentType::Root
        {
            info["parentType"] = serde_json::json!(parent_type);
        }
    }
    info
}

fn created_notifications(
    sessions: &SessionFactsCache,
    session_id: &str,
    message: &Message,
) -> Vec<Notification> {
    // 客户端按 parentID 把助手消息归到一轮：父消息是开始这一轮的用户输入或工具结果。
    // 请求组装期写进会话的附件和扩展消息（日期、上一轮用量、技能清单等）属于同一次
    // 请求，不改变归属——把它们记成父消息会让客户端把回复归到附件上，那一轮就被判成
    // 没有回答。
    let parent_id = matches!(message, Message::Assistant(_))
        .then(|| sessions.parent_for_assistant(session_id))
        .flatten();
    let Some(info) = message_info(message, session_id, parent_id.as_deref()) else {
        return Vec::new();
    };
    let head = message.head();
    if matches!(message, Message::User(_) | Message::Tool(_)) {
        sessions.note_user_message(session_id, &head.id.0);
    }
    let scope = || NotificationScope::Session {
        session_id: session_id.to_owned(),
    };
    let mut events = vec![Notification {
        event_type: "message.created",
        scope: scope(),
        parent_session_id: None,
        payload: serde_json::json!({ "sessionID": session_id, "info": info }),
    }];
    // 用户输入没有模型增量。仅补发可持久化的用户正文，片段标识与历史查询一致。
    if matches!(message, Message::User(_))
        && head.is_persist
        && head
            .meta
            .get("isCompactSummary")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
    {
        for (index, block) in message.blocks().iter().enumerate() {
            if let MessageBlock::Text { text } = block {
                let part =
                    crate::codeagent::session::view::text_part(session_id, &head.id.0, index, text);
                events.push(Notification {
                    event_type: "message.part.updated",
                    scope: scope(),
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": session_id,
                        "part": part,
                        "time": now_ms(),
                    }),
                });
            }
        }
    }
    events
}

/// `message.created` 与 `message.removed` 的 `info`。
///
/// 结构与 SDK 契约里的 `UserMessage` / `AssistantMessage` 一致：`id`、`sessionID`、`role` 直接放在
/// `info` 里。助手消息的 `parentID` 是它所回复的用户消息，客户端据此把回复归到对应的一轮；拿不到
/// 父消息时为 `null`。system 角色没有对应的线上结构，返回 `None`。
fn message_info(
    message: &Message,
    session_id: &str,
    parent_id: Option<&str>,
) -> Option<serde_json::Value> {
    if message.head().is_mute {
        return None;
    }
    let role = match message {
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => {
            return None;
        }
        // 工具结果是模型下一轮回复的输入：SDK 契约把它作为用户消息，客户端据它的 ID 认定后续回复的归属。
        Message::User(_) | Message::Tool(_) => "user",
        // 附件和扩展消息显示为用户消息；没有可显示的片段时没有通知。
        Message::Attachment(_) | Message::Extension(_) => {
            attachment_parts(session_id, message)?;
            "user"
        }
        Message::Assistant(_) => "assistant",
    };
    Some(serde_json::json!({
        "id": message.head().id.0,
        "sessionID": session_id,
        "role": role,
        "time": { "created": now_ms() },
        "parentID": parent_id,
        "modelID": "",
        "providerID": "",
        "agent": "",
    }))
}

/// `message.updated` 的 `info`：与 `message.created` 相同的消息结构。
///
/// SDK 契约把这里定义为完整的用户或助手消息，且不接受额外字段。客户端从 `id`、`sessionID` 和
/// `parentID` 认定这条消息属于哪一轮；回复正文由 `message.part.*` 事件携带。system 角色没有对应的
/// 线上结构，返回 `None`。
fn message_body_info(
    message: &Message,
    session_id: &str,
    parent_id: Option<&str>,
) -> Option<serde_json::Value> {
    message_info(message, session_id, parent_id)
}

/// 附件或扩展消息给界面的片段，与消息接口里的片段一致（见会话插件的 `view::attachment_parts`）；
/// 没有可显示的片段时为 `None`。
fn attachment_parts(session_id: &str, message: &Message) -> Option<Vec<serde_json::Value>> {
    crate::codeagent::session::view::attachment_parts(session_id, message.provider()?)
}

/// 当前时刻，Unix 毫秒。
fn now_ms() -> f64 {
    let now = chrono::Utc::now();
    now.timestamp() as f64 * 1000.0 + f64::from(now.timestamp_subsec_nanos()) / 1e6
}

#[cfg(test)]
#[path = "../../../../tests/unit/plugin/codeagent/session/public_events/tests.rs"]
mod tests;
