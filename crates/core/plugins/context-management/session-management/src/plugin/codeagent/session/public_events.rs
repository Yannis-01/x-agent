//! 会话管理插件发布的会话与上下文事件的公开投影。
//!
//! 事件都由本插件发出（会话生命周期与消息事件来自本组件，元数据、压缩、文件历史与用量
//! 事件来自同一 crate 内的其它组件）。这里只按事件携带的会话标识选择通知范围，并在本
//! 代次内维护 `session.created` / `session.updated` 所需的会话登记事实与助手消息的父消息。

use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
use context_management_contracts::session::file_backup::FileHistoryUpdatedPayload;
use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
use context_management_contracts::session::service::session_revert::events::{
    MessageRemovedEvent, SessionRevertedEvent,
};
use context_management_contracts::session::service::{
    MessageCreatedEvent, SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent,
    SessionStateRestoredEvent,
};
use context_management_contracts::session::session_meta::MetaChangedEntry;
use context_management_contracts::session::session_revert::events::MessageRemovedPayload;
use context_management_contracts::session::{Message, MessageBlock, MessageExt, ParentType};
use context_management_contracts::session_management::compact::{
    CompactBoundary, CompactTrigger, CompactionDelta, CompactionEnded, CompactionStarted,
    SessionCompacted,
};
use context_management_contracts::session_management::service::compact::{
    CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
    SessionCompactedEvent,
};
use context_management_contracts::session_slug;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope, SessionId};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::public_events::{
    ErasedMapping, EventMapping, EventVisibility, Notification, NotificationScope,
    PublicEventMappingService,
};
use core_wire::events::file_history::EventFileHistoryUpdatedProperties;
use core_wire::events::session::EventSessionRevertedProperties;
use core_wire::requests::prompt::PermissionModeInput;
use permission_contracts::PERMISSION_MODE_META_NAME;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::codeagent::session::queries::{META_CUSTOM_TITLE, META_FIRST_PROMPT, META_TAG};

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
                        "info": session_info(
                            session_id.as_str(),
                            &session_facts,
                            &title,
                            &[],
                        ),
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
    // 回退完成：`session.reverted`，带目标消息、轮内检查点与可选快照。
    let session_reverted = {
        EventMapping::<SessionRevertedEvent>::new(
            "session_reverted",
            &["session.reverted"],
            EventVisibility::Workspace,
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                let mut notification = Notification {
                    event_type: "session.reverted",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": session_id.as_str() }),
                };
                let properties = EventSessionRevertedProperties {
                    session_id: session_id.to_string(),
                    message_id: Some(payload.message_id.0.clone()),
                    part_id: payload.part_id.as_ref().map(|part_id| part_id.to_string()),
                    snapshot: payload.snapshot.as_ref().map(|snapshot| {
                        snapshot
                            .iter()
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect()
                    }),
                };
                notification.payload = serde_json::to_value(properties).ok()?;
                Some(notification)
            },
        )
        .into()
    };
    // 文件历史变更：`file_history.updated`，载荷只带会话 ID（可选文件历史明细未发布）。
    let file_history_updated = EventMapping::<FileHistoryUpdatedEvent>::new(
        "file_history_updated",
        &["file_history.updated"],
        EventVisibility::Workspace,
        move |envelope: &EventEnvelope<FileHistoryUpdatedPayload>| {
            let session_id = envelope.session_id();
            let mut notification = Notification {
                event_type: "file_history.updated",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::json!({ "sessionID": session_id.as_str() }),
            };
            notification.payload = serde_json::to_value(EventFileHistoryUpdatedProperties {
                session_id: session_id.to_string(),
                file_history: None,
            })
            .ok()?;
            Some(notification)
        },
    )
    .into();
    let meta_updated = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<SessionMetaUpdatedEvent>::new(
            "session_meta_updated",
            &["session.updated"],
            EventVisibility::Workspace,
            // 每次写入各发一条：通知带的是本次变更，合并会丢掉中间那次写入的键。
            move |envelope| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                sessions.set_title(session_id.as_str(), &payload.title);
                let session_facts = sessions.facts(session_id.as_str())?;
                Some(Notification {
                    event_type: "session.updated",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": session_id.as_str(),
                        "info": session_info(
                            session_id.as_str(),
                            &session_facts,
                            &payload.title,
                            &payload.changed_entries,
                        ),
                    }),
                })
            },
        )
        .into()
    };
    let compact_boundary = EventMapping::<CompactBoundaryEvent>::new(
        "compact_boundary",
        &["compact_boundary"],
        EventVisibility::Workspace,
        move |envelope: &EventEnvelope<CompactBoundary>| {
            let session_id = envelope.session_id();
            let payload = &envelope.properties;
            Some(Notification {
                event_type: "compact_boundary",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::json!({
                    // `compact_boundary` 不在 core-wire 契约里，按固定格式发：
                    // {sessionID, trigger, preTokens, messageSummarized, preservedSegment}
                    "sessionID": session_id.as_str(),
                    "trigger": match payload.trigger {
                        CompactTrigger::Manual => "manual",
                        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                    },
                    "preTokens": payload.pre_tokens,
                    "messageSummarized": payload.messages_summarized,
                    "preservedSegment": payload.preserved_segment,
                }),
            })
        },
    )
    .into();
    let compaction_ended = EventMapping::<CompactionEndedEvent>::new(
        "compaction_ended",
        &["session.next.compaction.ended"],
        EventVisibility::Workspace,
        move |envelope: &EventEnvelope<CompactionEnded>| {
            let session_id = envelope.session_id();
            let payload = &envelope.properties;
            let mut properties = serde_json::json!({
                "timestamp": now_ms(),
                "sessionID": session_id.as_str(),
                "messageID": format!("compact-summary-{}", payload.operation_id),
                // wire 的 reason 只有 auto / manual，按触发来源区分；
                // 失败与中止的明细走可选的 `error`。
                "reason": match payload.trigger {
                    CompactTrigger::Manual => "manual",
                    CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                },
                "text": payload.summary_text.as_deref().unwrap_or_default(),
                "recent": payload.recent.as_deref().unwrap_or_default(),
            });
            if let Some(pre_tokens) = payload.pre_tokens {
                properties["preTokens"] = serde_json::json!(pre_tokens as f64);
            }
            if let Some(post_tokens) = payload.post_tokens {
                properties["postTokens"] = serde_json::json!(post_tokens as f64);
            }
            if let Some(summary_text) = &payload.summary_text {
                properties["summaryText"] = serde_json::json!(summary_text);
            }
            if let Some(error) = &payload.error {
                properties["error"] = serde_json::json!(error);
            }
            Some(Notification {
                event_type: "session.next.compaction.ended",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: properties,
            })
        },
    )
    .into();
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
    // 上下文用量：`session-management/context/usage` 只在轮次结束时发布，不设节流；按 core-wire 的
    // `session.updated` 通知发出，`info` 是给客户端做增量刷新的最小快照。
    let context_usage = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<ContextUsageEvent>::new(
            "context_usage",
            &["session.updated"],
            EventVisibility::Workspace,
            move |envelope: &EventEnvelope<ContextUsage>| {
                let session_id = envelope.session_id();
                let payload = &envelope.properties;
                let facts = sessions.facts(session_id.as_str());
                Some(Notification {
                    event_type: "session.updated",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: context_usage_payload(&session_id, payload, facts.as_ref()),
                })
            },
        )
        .into()
    };
    let compaction_started = EventMapping::<CompactionStartedEvent>::new(
        "compaction_started",
        &["session.next.compaction.started"],
        EventVisibility::Workspace,
        move |envelope: &EventEnvelope<CompactionStarted>| {
            let session_id = envelope.session_id();
            let payload = &envelope.properties;
            Some(Notification {
                event_type: "session.next.compaction.started",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::json!({
                    "timestamp": now_ms(),
                    "sessionID": session_id.as_str(),
                    "messageID": format!("compact-summary-{}", payload.operation_id),
                    "reason": match payload.trigger {
                        CompactTrigger::Manual => "manual",
                        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                    },
                }),
            })
        },
    )
    .into();
    let compaction_delta = EventMapping::<CompactionDeltaEvent>::new(
        "compaction_delta",
        &["session.next.compaction.delta"],
        EventVisibility::Workspace,
        move |envelope: &EventEnvelope<CompactionDelta>| {
            let session_id = envelope.session_id();
            let payload = &envelope.properties;
            Some(Notification {
                event_type: "session.next.compaction.delta",
                scope: NotificationScope::Session {
                    session_id: session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::json!({
                    "timestamp": now_ms(),
                    "sessionID": session_id.as_str(),
                    "messageID": format!("compact-summary-{}", payload.operation_id),
                    "text": payload.text,
                }),
            })
        },
    )
    .into();
    vec![
        created,
        restored,
        closed,
        deleted,
        message_created,
        message_updated,
        message_removed,
        session_reverted,
        file_history_updated,
        meta_updated,
        compact_boundary,
        compaction_ended,
        session_compacted,
        context_usage,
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
        "info": session_info(session_id, &facts, title, &[]),
    })
}

/// `session-management/context/usage` → `session.updated` 的载荷。
///
/// `SessionTokens` 没有独立的估算字段：缓存写入与命中之和放在 `cache.read`，已用的上下文
/// 总量放在 `contextTokens`，当前模型的窗口上限放在 `contextWindow`。客户端要「已用 + 窗口」
/// 两项都齐才换算占用比例，所以窗口解析不到（0）时仍照发，由客户端按未知处理。
///
/// `directory` 只在会话登记过工作目录时带上：客户端用它把这次测量绑定到当前工作区，缺了就
/// 丢弃整条测量——用量是会话级的，跨工作区的样本会让侧栏显示错误的占用。父会话与形态随
/// 登记的会话事实一并带上，客户端合并这条 `session.updated` 时不会把父子关系覆盖成未知。
fn context_usage_payload(
    session_id: &SessionId,
    payload: &ContextUsage,
    facts: Option<&SessionFacts>,
) -> serde_json::Value {
    let session_id = session_id.as_str();
    let mut info = serde_json::json!({
        "id": session_id,
        "tokens": {
            "input": payload.input_usage as f64,
            "output": payload.output_usage as f64,
            "cache": { "read": payload.cache_usage as f64 },
            "contextTokens": payload.estimate_total_usage as f64,
            "contextWindow": payload.context_window as f64,
        },
    });
    if let Some(facts) = facts {
        info["directory"] = serde_json::Value::String(facts.directory.clone());
        if let Some(parent) = &facts.parent_session_id {
            info["parentID"] = serde_json::json!(parent);
            if let Some(parent_type) = facts.parent_type
                && parent_type != ParentType::Root
            {
                info["parentType"] = serde_json::json!(parent_type);
            }
        }
    }
    serde_json::json!({
        "sessionID": session_id,
        "info": info,
    })
}

/// `session.created` 与 `session.updated` 的 `info`：`core-wire` 定义的会话结构。
///
/// `title` 是事件的发布方解析好的显示标题。`core-wire` 要求必填、而会话没有对应数据的字段取
/// 固定值：`slug` 是会话 ID 派生的短标识（[`session_slug`]），`version` 是本程序的版本号。
fn session_info(
    session_id: &str,
    facts: &SessionFacts,
    title: &str,
    changed: &[MetaChangedEntry],
) -> serde_json::Value {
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
    if changed.is_empty() {
        return info;
    }
    let mut metadata = serde_json::Map::new();
    for entry in changed {
        // 墓碑（`value` 为 `None`）表示该键已被删除：合并型客户端要的是「没有这个键」。
        let Some(value) = entry.value.as_ref() else {
            continue;
        };
        metadata.insert(entry.name.clone(), value.clone());
        // 顶层字段是强类型字符串，形态不符的值只留在 `metadata`。
        if let Some(text) = value.as_str().filter(|text| !text.trim().is_empty()) {
            mirror_top_level_field(&mut info, &entry.name, text);
        }
    }
    if !metadata.is_empty() {
        info["metadata"] = serde_json::Value::Object(metadata);
    }
    info
}

/// 元数据字段名 → `core-wire` `Session` 已有的顶层可选字段。
///
/// 映射是固定的：新增的元数据键一律只进 `metadata`，不再往契约里加字段。
const TOP_LEVEL_FIELD_OF: [(&str, &str); 3] = [
    (META_CUSTOM_TITLE, "customTitle"),
    (META_FIRST_PROMPT, "firstPrompt"),
    (META_TAG, "tag"),
];

/// 把一条变更镜像到已有的顶层字段。只处理能落到既有字段上的键：
///
/// - [`TOP_LEVEL_FIELD_OF`] 里的键直接写字符串；
/// - 权限模式写进 `permission_mode`（`core-wire` 的这个字段没有 camelCase 别名），值不是已知
///   模式时只留在 `metadata`，不让整条通知解析失败。
fn mirror_top_level_field(info: &mut serde_json::Value, name: &str, text: &str) {
    if let Some((_, field)) = TOP_LEVEL_FIELD_OF.iter().find(|(key, _)| *key == name) {
        info[*field] = serde_json::json!(text);
        return;
    }
    if name == PERMISSION_MODE_META_NAME
        && let Ok(mode) = serde_json::from_value::<PermissionModeInput>(serde_json::json!(text))
    {
        info["permission_mode"] = serde_json::json!(mode);
    }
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
