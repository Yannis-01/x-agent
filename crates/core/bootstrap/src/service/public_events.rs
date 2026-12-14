//! 公开事件插件的宿主声明：从业务通知构造事实，不持有 SSE 连接或访问业务存储。
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use goal_contracts::SessionGoalUpdatedEvent;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use task_jobs_contracts::TaskEventRouting;

pub(super) use codeagent_plugin_sdk_integration::plugin::public_events::{
    ErasedMapping, EventMapping, Notification, NotificationScope, PublicEventAdapters,
    PublicEventAdaptersPlugin,
};
use core_contracts::sse_event::EventAppendError;

pub(super) fn catalog_for(
    mappings: &[ErasedMapping],
) -> Result<codeagent_plugin_sdk_integration::sse_event_bus::PublicEventCatalog, EventAppendError> {
    use codeagent_plugin_sdk_integration::sse_event_bus::{EventVisibility, PublicEventCatalog};
    let mut catalog = PublicEventCatalog::default();
    // 普通映射和准入目录共用声明，模型增量与直接 Process 发送口另行显式登记。
    for mapping in mappings {
        mapping.register_catalog(&mut catalog)?;
    }
    // 模型增量、工具进度与文件变更由运行时投影直接写入，不经业务映射，需在此显式登记。
    for event_type in [
        "message.part.delta",
        "message.part.updated",
        "session.next.tool.progress",
        "file.edited",
        "file.watcher.updated",
    ] {
        catalog.register(event_type, EventVisibility::Workspace)?;
    }
    for event_type in [
        "global.config.updated",
        "providers.refreshed",
        "server.instance.disposed",
        "server.reloaded",
    ] {
        catalog.register(event_type, EventVisibility::Process)?;
    }
    catalog.register(
        codeagent_plugin_sdk_integration::sse_event_bus::CATALOG_UPDATED,
        EventVisibility::WorkspaceOrProcess,
    )?;
    Ok(catalog)
}

#[cfg(test)]
pub(super) fn catalog()
-> Result<codeagent_plugin_sdk_integration::sse_event_bus::PublicEventCatalog, EventAppendError> {
    let sessions = std::sync::Arc::new(ServiceSessions::default());
    let mut mappings = permission_event_mappings(sessions.clone());
    mappings.extend(question_event_mappings());
    mappings.extend(task_event_mappings());
    mappings.extend(todo_event_mappings());
    mappings.extend(context_event_mappings(sessions));
    catalog_for(&mappings)
}
/// 从适配器内的消息关联表补全工具调用的消息标识；不推导 workspace 或查询会话存储。
fn complete_message_id(
    sessions: &ServiceSessions,
    session_id: &str,
    properties: &mut codeagent_plugin_permission::contracts::services::permission::events::PermissionRequestAskedProperties,
) {
    let Some(call_id) = properties.call_id.as_deref() else {
        return;
    };
    if properties.message_id.is_none() {
        properties.message_id = sessions.message_for_tool_call(session_id, call_id);
    }
}

/// 权限事件按会话路由：会话归属取事件外层的会话标识，载荷只带属性。
/// 没有会话的事件没有路由范围，不对外发布。
fn session_notification<P: serde::Serialize>(
    event_type: &'static str,
    event: &codeagent_plugin_permission::contracts::services::permission::events::EventEnvelope<P>,
) -> Option<Notification> {
    let session_id = event.session_id.clone()?;
    Some(Notification {
        event_type,
        scope: NotificationScope::Session { session_id },
        parent_session_id: None,
        payload: serde_json::to_value(&event.properties).ok()?,
    })
}

/// 权限审批事件按继承树根节点路由；没有继承树或根节点自己发起时保持原会话。
fn routed_session_notification<P>(
    event_type: &'static str,
    event: &codeagent_plugin_permission::contracts::services::permission::events::EventEnvelope<P>,
    routing_session_id: Option<&str>,
) -> Option<Notification>
where
    P: serde::Serialize,
{
    let origin_session_id = event.session_id.clone()?;
    let session_id = routing_session_id
        .map(str::to_owned)
        .unwrap_or(origin_session_id);
    Some(Notification {
        event_type,
        scope: NotificationScope::Session { session_id },
        parent_session_id: None,
        payload: serde_json::to_value(&event.properties).ok()?,
    })
}

pub(super) fn permission_event_mappings(sessions: Arc<ServiceSessions>) -> Vec<ErasedMapping> {
    use codeagent_plugin_permission::contracts::services::permission::events::{
        EventEnvelope, PermissionRequestAsked, PermissionRequestAskedProperties,
        PermissionRequestEffectResolved, PermissionRequestResolved, PermissionRequestTimedOut,
        PermissionRulesUpdated, PermissionSessionModeChanged, WorkingDirectoriesUpdated,
    };
    let visibility = codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace;
    // 审批请求提出：按调用标识补全消息标识。
    let asked = {
        let sessions = Arc::clone(&sessions);
        EventMapping::<PermissionRequestAsked>::new(
            "permission_asked",
            &["permission.asked"],
            visibility,
            move |event: &EventEnvelope<PermissionRequestAskedProperties>| {
                // 工具定位信息属于发起询问的子会话，按事件的原始会话补全。
                let origin_session_id = event.session_id.clone()?;
                let mut properties = event.properties.clone();
                complete_message_id(&sessions, &origin_session_id, &mut properties);
                // 子代理的询问按继承树根节点路由到父会话；根节点自己发起的询问保持原会话。
                let notification_session_id = properties
                    .inheritance_tree
                    .as_ref()
                    .and_then(permission_contracts::subagent_root_agent_id)
                    .map_or(origin_session_id, |root_id| root_id.as_str().to_owned());
                Some(Notification {
                    event_type: "permission.asked",
                    scope: NotificationScope::Session {
                        session_id: notification_session_id,
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(&properties).ok()?,
                })
            },
        )
        .into()
    };
    // 审批请求到期。
    let timeout = EventMapping::<PermissionRequestTimedOut>::new(
        "permission_timeout",
        &["permission.timeout"],
        visibility,
        |event| {
            routed_session_notification(
                "permission.timeout",
                event,
                permission_contracts::permission_routing_session_id(
                    event.properties.inheritance_tree.as_ref(),
                ),
            )
        },
    )
    .into();
    // 审批请求结束：用户回复、拒绝、到期或取消。
    let replied = EventMapping::<PermissionRequestResolved>::new(
        "permission_replied",
        &["permission.replied"],
        visibility,
        |event| {
            routed_session_notification(
                "permission.replied",
                event,
                permission_contracts::permission_routing_session_id(
                    event.properties.inheritance_tree.as_ref(),
                ),
            )
        },
    )
    .into();
    // 长期授权结果：用户选择“始终允许”后，再发一条带实际生效回复的回复事件。
    let effect_resolved = EventMapping::<PermissionRequestEffectResolved>::new(
        "permission_effect_resolved",
        &["permission.replied"],
        visibility,
        |event| {
            routed_session_notification(
                "permission.replied",
                event,
                permission_contracts::permission_routing_session_id(
                    event.properties.inheritance_tree.as_ref(),
                ),
            )
        },
    )
    .into();
    // 会话权限模式切换。
    let mode_changed = EventMapping::<PermissionSessionModeChanged>::new(
        "permission_mode_changed",
        &["permission.mode_changed"],
        visibility,
        |event| session_notification("permission.mode_changed", event),
    )
    .into();
    // 规则变更：会话级规则更新发给该会话；工作区级规则更新没有会话，发给这个工作区下
    // 当前已绑定的每个会话，各带自己的会话标识。
    let rules_updated = EventMapping::<PermissionRulesUpdated>::new(
        "permission_rules_updated",
        &["permission.rules_updated"],
        visibility,
        |event| {
            let payload = serde_json::to_value(&event.properties).ok()?;
            let scope = match event.session_id.clone() {
                Some(session_id) => NotificationScope::Session { session_id },
                None => NotificationScope::Workspace {
                    workspace: event.workspace.clone()?,
                },
            };
            Some(Notification {
                event_type: "permission.rules_updated",
                scope,
                parent_session_id: None,
                payload,
            })
        },
    )
    .into();
    // 保留远端新增事件：声明输出类型并沿已有会话 Scope 路由，由发送插件完成格式转换。
    let directories_updated = EventMapping::<WorkingDirectoriesUpdated>::new(
        "working_directories_updated",
        &["working_directories.updated"],
        visibility,
        move |properties| {
            Some(Notification {
                event_type: "working_directories.updated",
                scope: NotificationScope::Session {
                    session_id: properties.session_id.clone(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(properties).ok()?,
            })
        },
    )
    .into();
    vec![
        asked,
        timeout,
        replied,
        effect_resolved,
        mode_changed,
        rules_updated,
        directories_updated,
    ]
}
/// `task.*` 事件对外的属性：去掉只在进程内传递的 `_jobs_*` 路由与投递提示字段。
pub(crate) fn task_event_public_payload<E: serde::Serialize>(
    properties: &E,
) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(properties).ok()?;
    let map = value.as_object_mut()?;
    map.remove(TaskEventRouting::PARENT_FIELD);
    map.remove(TaskEventRouting::ACKNOWLEDGED_FIELD);
    Some(value)
}

/// 只有 `task.started` 声明了的登记属性：公开投影时从其余 `task.*` 事件上剥掉。
///
/// 登记属性是**一份** map，登记簿在 started 与 notification 上都原样展平；而 SDK 的
/// `EventTaskNotificationProperties` / `EventTaskProgressProperties` 开着
/// `deny_unknown_fields` 且没有这些字段。同一条属性原样带出会让终态事件不可解析，所以在公开
/// 投影这一步按事件类型裁掉。
///
/// 契约在 CodeAgentContracts 给这两类事件补齐字段之后，这张表与 [`without_started_only`] 的
/// 调用点应当一起删除。
const STARTED_ONLY_ATTRIBUTES: &[&str] = &["parent_agent_id"];

/// 从公开载荷上剥掉 [`STARTED_ONLY_ATTRIBUTES`] 里的键；键不存在时原样返回。
fn without_started_only(mut payload: serde_json::Value) -> serde_json::Value {
    if let Some(map) = payload.as_object_mut() {
        for key in STARTED_ONLY_ATTRIBUTES {
            map.remove(*key);
        }
    }
    payload
}

/// `task.notification` 的公开载荷：在通用裁剪之外再去掉 started-only 属性。
///
/// 收成具名函数而不是在闭包里内联，是为了让“终态事件不带这些键”能被单测直接钉住（闭包本身只
/// 负责选 Scope 与事件名）。
fn task_notification_payload(
    properties: &codeagent_plugin_task_jobs::plugin::jobs::TaskNotificationProperties,
) -> Option<serde_json::Value> {
    Some(without_started_only(task_event_public_payload(properties)?))
}

/// 任务通知映射：`task.started` / `task.progress` / `task.notification` 按会话路由。
///
/// 任务状态只存在于进程内的注册表，事件直接来自后台任务插件，不经过会话存储；
/// 公开适配器按会话已有的 Scope 绑定路由，缺少绑定时不降级为全局事件。
pub(super) fn task_event_mappings() -> Vec<ErasedMapping> {
    use codeagent_plugin_task_jobs::plugin::jobs::{TaskNotification, TaskProgress, TaskStarted};
    fn notification<E>(
        event_type: &'static str,
        session_id: String,
        parent_session_id: Option<String>,
        payload: serde_json::Value,
    ) -> Option<Notification>
    where
        E: cordis_rs::Event<Output = ()>,
    {
        // 后台任务携带会话身份，发送口由业务生命周期预先建立。
        let scope = NotificationScope::Session { session_id };
        Some(Notification {
            event_type,
            scope,
            parent_session_id,
            payload,
        })
    }
    fn public_payload<E>(properties: &E) -> Option<serde_json::Value>
    where
        E: serde::Serialize,
    {
        task_event_public_payload(properties)
    }
    let started = {
        EventMapping::<TaskStarted>::new(
            "task_started",
            &["task.started"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                notification::<TaskStarted>(
                    "task.started",
                    properties.session_id.clone(),
                    properties.routing.parent_session_id.clone(),
                    public_payload(properties)?,
                )
            },
        )
        .into()
    };
    let progress = {
        EventMapping::<TaskProgress>::new(
            "task_progress",
            &["task.progress"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                notification::<TaskProgress>(
                    "task.progress",
                    properties.session_id.clone(),
                    properties.routing.parent_session_id.clone(),
                    public_payload(properties)?,
                )
            },
        )
        .into()
    };
    let completed = {
        EventMapping::<TaskNotification>::new(
            "task_notification",
            &["task.notification"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                notification::<TaskNotification>(
                    "task.notification",
                    properties.session_id.clone(),
                    properties.routing.parent_session_id.clone(),
                    // 终态事件不声明 started-only 属性，带出去会让严格消费方解析失败。
                    task_notification_payload(properties)?,
                )
            },
        )
        .into()
    };
    vec![started, progress, completed]
}

/// 待办通知映射：`todo.updated` 按会话路由。
///
/// 待办与任务列表只存在于工具插件的内存与任务目录，变更由工具插件直接发出，
/// 不经过会话存储；与任务通知一致，只沿会话已有的 Scope 绑定发布。
pub(super) fn todo_event_mappings() -> Vec<ErasedMapping> {
    use codeagent_plugin_tool_task_list::{TodoUpdated, TodoUpdatedProperties};
    vec![
        EventMapping::<TodoUpdated>::new(
            "todo_updated",
            &["todo.updated"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                let TodoUpdatedProperties { session_id, .. } = properties;
                Some(Notification {
                    event_type: "todo.updated",
                    scope: NotificationScope::Session {
                        session_id: session_id.clone(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(properties).ok()?,
                })
            },
        )
        .into(),
    ]
}

/// 问答通知映射：`question.asked` / `question.replied` / `question.rejected` 按
/// 会话路由，客户端据此在会话切换时重新渲染问答卡片。
///
/// 与权限审批一致，问答状态只存在于进程内的挂起表，事件直接来自工具插件，
/// 不经过会话存储，因此这里不需要读库，只用会话目录决定通知范围。
pub(super) fn question_event_mappings() -> Vec<ErasedMapping> {
    use codeagent_plugin_tool_ask_user::{QuestionAsked, QuestionRejected, QuestionReplied};
    fn notification<E>(
        event_type: &'static str,
        session_id: String,
        payload: serde_json::Value,
    ) -> Option<Notification>
    where
        E: cordis_rs::Event<Output = ()>,
    {
        let scope = NotificationScope::Session { session_id };
        Some(Notification {
            event_type,
            scope,
            parent_session_id: None,
            payload,
        })
    }
    let asked = {
        EventMapping::<QuestionAsked>::new(
            "question_asked",
            &["question.asked"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                notification::<QuestionAsked>(
                    "question.asked",
                    properties.session_id.clone(),
                    serde_json::to_value(properties).ok()?,
                )
            },
        )
        .into()
    };
    let replied = {
        EventMapping::<QuestionReplied>::new(
            "question_replied",
            &["question.replied"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                notification::<QuestionReplied>(
                    "question.replied",
                    properties.session_id.clone(),
                    serde_json::to_value(properties).ok()?,
                )
            },
        )
        .into()
    };
    let rejected = {
        EventMapping::<QuestionRejected>::new(
            "question_rejected",
            &["question.rejected"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |properties| {
                notification::<QuestionRejected>(
                    "question.rejected",
                    properties.session_id.clone(),
                    serde_json::to_value(properties).ok()?,
                )
            },
        )
        .into()
    };
    vec![asked, replied, rejected]
}

/// MCP 问询事件映射：`mcp/elicitation.requested` 与 `mcp/elicitation.completed` 转换成
/// 对外的 `mcp.elicitation_request` 与 `mcp.elicitation_complete`。
///
/// 问询属于发起工具调用的会话时按会话路由。MCP 的连接是整个进程共用的，服务器在没有
/// 工具调用可归属时发起的问询没有会话，这时发给事件外层所指工作区下当前已绑定的每个
/// 会话。属性按对外协议的字段名组装，转换方法在契约里。
pub(super) fn mcp_event_mappings() -> Vec<ErasedMapping> {
    use mcp_contracts::{ElicitationCompletedEvent, ElicitationRequestedEvent};
    fn notification(
        event_type: &'static str,
        session_id: Option<String>,
        workspace: Option<String>,
        payload: serde_json::Value,
    ) -> Option<Notification> {
        let scope = match session_id {
            Some(session_id) => NotificationScope::Session { session_id },
            None => NotificationScope::Workspace {
                workspace: workspace?,
            },
        };
        Some(Notification {
            event_type,
            scope,
            parent_session_id: None,
            payload,
        })
    }
    let visibility = codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace;
    let requested = EventMapping::<ElicitationRequestedEvent>::new(
        "mcp_elicitation_requested",
        &["mcp.elicitation_request"],
        visibility,
        |event| {
            notification(
                "mcp.elicitation_request",
                event.session_id.clone(),
                event.workspace.clone(),
                event.properties.public_payload(),
            )
        },
    )
    .into();
    let completed = EventMapping::<ElicitationCompletedEvent>::new(
        "mcp_elicitation_completed",
        &["mcp.elicitation_complete"],
        visibility,
        |event| {
            notification(
                "mcp.elicitation_complete",
                event.session_id.clone(),
                event.workspace.clone(),
                event.properties.public_payload(),
            )
        },
    )
    .into();
    vec![requested, completed]
}

/// 只登记到会话服务的会话：组合根没有从存储层得到的登记数据。
///
/// 会话插件在会话登记和恢复时发布的事件带会话的工作目录和创建时刻，记在这里，供这个会话
/// 之后的消息、标题变更、关闭和删除事件使用。
#[derive(Default)]
pub(super) struct ServiceSessions(Mutex<HashMap<String, ServiceSession>>);

/// 关闭后保留会话显示信息的时长。
///
/// 删除请求在同一个调用里先关闭会话、再移除数据、最后发布 `session/next/deleted`，所以关闭后不
/// 立即丢弃显示信息，删除通知还要用它。超过窗口的关闭会话在下一次登记或关闭时清理，避免长时间
/// 运行后无限积累。
const CLOSED_SESSION_RETENTION: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
struct ServiceSession {
    cwd: PathBuf,
    /// 创建时刻，Unix 毫秒。
    created_at: f64,
    /// 关闭时刻；`None` 表示会话仍打开。删除通知仍需要显示信息。
    closed_at: Option<Instant>,
    /// 该会话最近一条用户消息的 ID；之后的助手消息以它为父消息。
    last_user_message_id: Option<String>,
    /// 助手消息里每个工具调用的 ID 到所属消息 ID 的映射，供权限请求补全 tool.messageID。
    tool_call_messages: HashMap<String, String>,
}

impl ServiceSession {
    fn expired(&self) -> bool {
        self.closed_at
            .is_some_and(|closed_at| closed_at.elapsed() >= CLOSED_SESSION_RETENTION)
    }
}

impl ServiceSessions {
    fn get(&self, session_id: &str) -> Option<ServiceSession> {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            sessions.get(session_id).cloned()
        })
    }

    fn insert(&self, session_id: &str, session: ServiceSession) {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            sessions.insert(session_id.to_owned(), session);
        });
    }

    /// 会话关闭后短暂保留显示缓存，直到删除通知用完或超过保留窗口。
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

    /// 记录一条用户消息：该会话之后的助手消息以它为父消息。
    fn note_user_message(&self, session_id: &str, message_id: &str) {
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.last_user_message_id = Some(message_id.to_owned());
            }
        });
    }

    /// 该会话最近一条用户消息的 ID，作为助手消息的父消息。
    fn parent_for_assistant(&self, session_id: &str) -> Option<String> {
        self.get(session_id)?.last_user_message_id
    }

    /// 记录助手消息里每个工具调用所属的消息。
    fn note_tool_calls(&self, session_id: &str, message: &Message) {
        let calls: Vec<(String, String)> = message
            .blocks()
            .iter()
            .filter_map(|block| match block {
                MessageBlock::ToolUse { id, .. } => {
                    Some((id.as_str().to_owned(), message.head().id.0.clone()))
                }
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            return;
        }
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.tool_call_messages.extend(calls);
            }
        });
    }

    /// 发起指定工具调用的助手消息 ID。
    fn message_for_tool_call(&self, session_id: &str, call_id: &str) -> Option<String> {
        self.get(session_id)?
            .tool_call_messages
            .get(call_id)
            .cloned()
    }

    fn with<R>(&self, update: impl FnOnce(&mut HashMap<String, ServiceSession>) -> R) -> R {
        update(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

/// 上下文插件与 Agent 运行时在 Cordis 事件总线上发布的会话与消息领域事件：翻译为客户端
/// 通知，载荷按 `core-wire` 为对应事件定义的结构组装（见 [`super::context_events`]）。
///
/// `session.created` 只在会话插件创建会话时产生，
/// 标题取创建请求里的 `title`。恢复已有会话不产生通知，只记下它的工作目录和创建时刻，供它
/// 之后的标题变更、消息和关闭通知组装显示字段；workspace 仍取业务已有绑定。
///
/// 会话关闭（`session/next/closed`）映射为对外 `session.deleted`：关闭后会话不再可用，沿用
/// 它兼容既有客户端。会话删除（`session/next/deleted`）映射为 `session.next.deleted`。
/// 两者都只带会话 ID：删除生效后不再有会话信息可回读，这与删除事务产生的最小删除通知一致。
pub(super) fn context_event_mappings(service_sessions: Arc<ServiceSessions>) -> Vec<ErasedMapping> {
    use super::context_events::{self, DEFAULT_TITLE, SessionFacts, now_ms};
    use super::runtime_events;
    use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
    use codeagent_plugin_agent_runtime::{QueueConsumedEvent, QueueSnapshotEvent};
    use codeagent_plugin_session_controller::SessionStatusEvent;
    use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
    use context_management_contracts::session::service::file_backup::events::FileHistoryUpdatedEvent;
    use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
    use context_management_contracts::session::service::session_revert::events::{
        MessageRemovedEvent, SessionRevertedEvent,
    };
    use context_management_contracts::session::service::{
        MessageCreatedEvent, SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent,
        SessionStateRestoredEvent,
    };
    use context_management_contracts::session_management::compact::{
        CompactBoundary, CompactTrigger, CompactionDelta, CompactionEnded, CompactionStarted,
        SessionCompacted,
    };
    use context_management_contracts::session_management::service::compact::{
        CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
        SessionCompactedEvent,
    };
    use core_wire::events::file_history::EventFileHistoryUpdatedProperties;
    use core_wire::events::session::EventSessionRevertedProperties;

    /// 组装会话信息所需的登记数据：会话插件在创建或恢复会话时给出的目录和创建时刻。更新时刻
    /// 取当前时刻：通知总在变更之后发出。
    fn facts(sessions: &ServiceSessions, session_id: &str) -> Option<SessionFacts> {
        sessions.get(session_id).map(|session| SessionFacts {
            directory: session.cwd.to_string_lossy().into_owned(),
            created_at: session.created_at,
            updated_at: now_ms(),
        })
    }

    let created = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionCreatedEvent>::new(
            "session_created",
            &["session.created"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                sessions.insert(
                    payload.session_id.as_str(),
                    ServiceSession {
                        cwd: payload.cwd.clone(),
                        created_at: now_ms(),
                        closed_at: None,
                        ..Default::default()
                    },
                );
                // 标题取创建请求里的 `title`，没有给出时用默认标题；随后的标题变更由
                // `session.updated` 通知。
                let title = requested_title(&payload.params);
                let session_facts = facts(&sessions, payload.session_id.as_str())?;
                Some(Notification {
                    event_type: "session.created",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": payload.session_id.as_str(),
                        "info": context_events::session_info(
                            payload.session_id.as_str(),
                            &session_facts,
                            title.as_deref().unwrap_or(DEFAULT_TITLE),
                            &[],
                        ),
                    }),
                })
            },
        )
        .into()
    };
    let restored = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionStateRestoredEvent>::new(
            "session_state_restored",
            &[],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                // 恢复已有会话不是新建，不产生对外通知；记下它的工作目录和创建时刻。
                // 新登记的时刻：转录没有可靠的创建时间时取当前时刻。
                let created_at = payload
                    .created_at
                    .filter(|created_at| *created_at > 0)
                    .map(|created_at| created_at as f64)
                    .unwrap_or_else(now_ms);
                sessions.insert(
                    payload.session_id.as_str(),
                    ServiceSession {
                        cwd: payload.cwd.clone(),
                        created_at,
                        closed_at: None,
                        ..Default::default()
                    },
                );
                None
            },
        )
        .into()
    };
    let closed = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionClosedEvent>::new(
            "session_closed",
            &["session.deleted"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                // 关闭后会话不再可用：对外沿用 `session.deleted`，兼容既有客户端。
                let notification = Notification {
                    event_type: "session.deleted",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": payload.session_id.as_str() }),
                };
                // 保留显示缓存供紧接着的 session/next/deleted 使用，不改变业务 Scope 绑定。
                sessions.close(payload.session_id.as_str());
                Some(notification)
            },
        )
        .into()
    };
    let deleted = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionDeletedEvent>::new(
            "session_deleted",
            &["session.next.deleted"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                // 删除通知构造完再丢弃显示缓存；真实 Scope 释放仍由业务负责。
                let notification = Notification {
                    event_type: "session.next.deleted",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": payload.session_id.as_str() }),
                };
                sessions.remove(payload.session_id.as_str());
                Some(notification)
            },
        )
        .into()
    };
    // 追加成功发 `message.created`：消息内容由随后的 `message.part.*` 事件携带。
    let message_created = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<MessageCreatedEvent>::new(
            "message_created",
            &["message.created"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let session_id = payload.session_id.as_str();
                let message = &payload.message;
                // 客户端按 parentID 把助手消息归到一轮：父消息是开始这一轮的用户输入或工具结果。
                // 请求组装期写进会话的附件和扩展消息（日期、上一轮用量、技能清单等）属于同一次
                // 请求，不改变归属——把它们记成父消息会让客户端把回复归到附件上，那一轮就被判成
                // 没有回答。
                let starts_turn = matches!(message, Message::User(_) | Message::Tool(_));
                let visible = context_events::message_info(message, session_id, None).is_some();
                if starts_turn && visible {
                    sessions.note_user_message(session_id, &message.head().id.0);
                }
                let parent_id = matches!(message, Message::Assistant(_))
                    .then(|| sessions.parent_for_assistant(session_id))
                    .flatten();
                sessions.note_tool_calls(session_id, message);
                let mut notification_payload = serde_json::json!({ "sessionID": session_id });
                // system 角色没有可表达的消息头；`message.created` 拿不到可显示内容时没有通知。
                notification_payload["info"] =
                    context_events::message_info(message, session_id, parent_id.as_deref())?;
                Some(Notification {
                    event_type: "message.created",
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
    // 模型回复开始（Agent 运行时发布）：`message.created` 先认定这一轮的助手消息；正文随后由
    // 内容块事件和会话写入产生的 `message.updated` 带出。自动重试的每次尝试有自己的消息标识，
    // 各发一条；公开适配器只取已绑定的会话 Scope，缺失时拒绝发布。
    let reply_started = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmReplyStartedEvent>::new(
            "llm_reply_started",
            &["message.created"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let session_id = payload.session_id.to_string();
                let parent_id = sessions.parent_for_assistant(session_id.as_str());
                let mut notification = Notification {
                    event_type: "message.created",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": session_id.as_str() }),
                };
                notification.payload["info"] =
                    runtime_events::reply_started_info(&payload, parent_id.as_deref());
                Some(notification)
            },
        )
        .into()
    };
    // 回复被放弃或失败：这条尝试对外认定过，按它认定时的消息标识发 `message.updated`，
    // `finish` 为失败并带原因，客户端据此结束这条助手消息。成功结束时没有这条通知。
    // 认定归属之后紧接着补一条带正文的 `message.updated`：运行时的内容块事件先于助手消息到达，
    // 客户端在认定回复之前收到的内容块不会显示。
    let reply_completed = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmReplyCompletedEvent>::new(
            "llm_reply_completed",
            &["message.updated"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let session_id = payload.session_id.to_string();
                let parent_id = sessions.parent_for_assistant(session_id.as_str());
                let info = runtime_events::reply_failed_info(&payload, parent_id.as_deref())?;
                let mut notification = Notification {
                    event_type: "message.updated",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": session_id.as_str() }),
                };
                notification.payload["info"] = info;
                Some(notification)
            },
        )
        .into()
    };
    // 会话写入产生的 `message.updated`：与 `message.created` 一样带父消息 ID，客户端据此把回复归到一轮。
    let message_updated = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<MessageCreatedEvent>::new(
            "message_body_updated",
            &["message.updated"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let session_id = payload.session_id.as_str();
                let parent_id = matches!(payload.message, Message::Assistant(_))
                    .then(|| sessions.parent_for_assistant(session_id))
                    .flatten();
                let mut notification_payload = serde_json::json!({ "sessionID": session_id });
                notification_payload["info"] = context_events::message_body_info(
                    &payload.message,
                    session_id,
                    parent_id.as_deref(),
                )?;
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
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let message = payload.info.as_ref().map(|info| &info.message);
                let session_id = payload.session_id.as_str();
                let mut notification_payload = serde_json::json!({ "sessionID": session_id });
                if let Some(message) = message {
                    // system 角色没有可表达的消息头；删除通知仍应保留 sessionID/messageID，
                    // 不能因为可选的 info 转换失败而丢掉整条通知。
                    if let Some(info) = context_events::message_info(message, session_id, None) {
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
            "session_reverted", &["session.reverted"], codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &context_management_contracts::session::session_revert::SessionRevertedPayload| {
                let mut notification = Notification {
                    event_type: "session.reverted",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": payload.session_id.as_str() }),
                };
                let properties = EventSessionRevertedProperties {
                    session_id: payload.session_id.to_string(),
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
    let file_history_updated = {
        EventMapping::<FileHistoryUpdatedEvent>::new(
            "file_history_updated", &["file_history.updated"], codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &context_management_contracts::session::file_backup::FileHistoryUpdatedPayload| {
                let mut notification = Notification {
                    event_type: "file_history.updated",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({ "sessionID": payload.session_id.as_str() }),
                };
                notification.payload =
                    serde_json::to_value(EventFileHistoryUpdatedProperties {
                        session_id: payload.session_id.to_string(),
                        file_history: None,
                    })
                    .ok()?;
                Some(notification)
            },
        )
        .into()
    };
    let meta_updated = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionMetaUpdatedEvent>::new(
            "session_meta_updated",
            &["session.updated"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            // 每次写入各发一条：通知带的是本次变更，合并会丢掉中间那次写入的键。
            move |payload| {
                let session_facts = facts(&sessions, payload.session_id.as_str())?;
                Some(Notification {
                    event_type: "session.updated",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": payload.session_id.as_str(),
                        "info": context_events::session_info(
                            payload.session_id.as_str(),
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
    // 模型分片和工具结果从真实执行 Scope 同步发布，避免会话级映射重复公开。
    // 会话生命周期事件沿已有 Scope 进入所属 workspace，全局视图按日志汇总。
    // `session.status` 是会话控制器对 `agent-runtime/agent.status_changed`
    // 和 `agent-runtime/agent.created` 的对外投影；它与 `session.state_changed` 两者都发，
    // 客户端按需消费其一即可。
    let state_changed = {
        EventMapping::<ev::AgentStatusChangedEvent>::new(
            "agent_status_changed",
            &["session.state_changed"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                Some(Notification {
                    event_type: "session.state_changed",
                    scope: NotificationScope::Session {
                        session_id: payload.identity.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(runtime_events::session_state_changed(&payload))
                        .ok()?,
                })
            },
        )
        .into()
    };
    // 状态变为空闲时追加 `session.idle`；它不节流，所以单独注册一条映射。
    let idle = {
        EventMapping::<ev::AgentStatusChangedEvent>::new(
            "agent_status_idle",
            &["session.idle"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let properties = runtime_events::session_idle(&payload)?;
                let session_id = properties.session_id.clone();
                Some(Notification {
                    event_type: "session.idle",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(properties).ok()?,
                })
            },
        )
        .into()
    };
    let completed = {
        EventMapping::<ev::AgentCompletedEvent>::new(
            "agent_completed",
            &["session.completed"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let session_id = payload.identity.session_id.to_string();
                Some(Notification {
                    event_type: "session.completed",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(runtime_events::session_completed(&payload))
                        .ok()?,
                })
            },
        )
        .into()
    };
    // 有错误信息才发 `session.error`，同样单独注册一条映射。
    let failed = {
        EventMapping::<ev::AgentCompletedEvent>::new(
            "agent_completed_error",
            &["session.error"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                let payload = &payload.properties;
                let properties = runtime_events::session_error(&payload)?;
                let session_id = properties.session_id.clone()?;
                Some(Notification {
                    event_type: "session.error",
                    scope: NotificationScope::Session {
                        session_id: session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(properties).ok()?,
                })
            },
        )
        .into()
    };
    let compact_boundary = {
        EventMapping::<CompactBoundaryEvent>::new(
            "compact_boundary",
            &["compact_boundary"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &CompactBoundary| {
                Some(Notification {
                    event_type: "compact_boundary",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        // `compact_boundary` 不在 core-wire 契约里，按固定格式发：
                        // {sessionID, trigger, preTokens, messageSummarized, preservedSegment}
                        "sessionID": payload.session_id.as_str(),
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
        .into()
    };
    let compaction_ended = {
        EventMapping::<CompactionEndedEvent>::new(
            "compaction_ended",
            &["session.next.compaction.ended"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &CompactionEnded| {
                let mut properties = serde_json::json!({
                    "timestamp": now_ms(),
                    "sessionID": payload.session_id.as_str(),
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
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: properties,
                })
            },
        )
        .into()
    };
    let session_compacted = {
        EventMapping::<SessionCompactedEvent>::new(
            "session_compacted",
            &["session.compacted"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &SessionCompacted| {
                Some(Notification {
                    event_type: "session.compacted",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        // core-wire 的 `session.compacted` 只认这些字段（deny_unknown_fields）；
                        // 其余统计项都是可选的，没有就不写。
                        "sessionID": payload.session_id.as_str(),
                        "trigger": match payload.trigger {
                            CompactTrigger::Manual => "manual",
                            CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                        },
                    }),
                })
            },
        )
        .into()
    };
    let status = {
        EventMapping::<SessionStatusEvent>::new(
            "session_status",
            &["session.status"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                Some(Notification {
                    event_type: "session.status",
                    scope: NotificationScope::Session {
                        session_id: payload.properties.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(&payload.properties).ok()?,
                })
            },
        )
        .into()
    };
    // 目标更新：goal 每次把目标写入会话元数据之后发布，载荷是写入之后的完整目标。宿主只是把它
    // 转给客户端，不解读目标。
    let goal_updated = {
        EventMapping::<SessionGoalUpdatedEvent>::new(
            "session_goal_updated",
            &["session.goal.updated"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload| {
                Some(Notification {
                    event_type: "session.goal.updated",
                    scope: NotificationScope::Session {
                        session_id: payload.properties.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::to_value(&payload.properties).ok()?,
                })
            },
        )
        .into()
    };
    // 上下文用量：`context/usage` 只在轮次结束时发布，不设节流；按 core-wire 的
    // `session.updated` 通知发出，`info` 只带会话 ID 与 `tokens`。
    let context_usage = {
        EventMapping::<ContextUsageEvent>::new(
            "context_usage",
            &["session.updated"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &ContextUsage| {
                // `SessionTokens` 没有独立的估算字段：缓存合并值放在 `read`，估算总量放在
                // `contextWindow`。
                Some(Notification {
                    event_type: "session.updated",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": payload.session_id.as_str(),
                        "info": {
                            "id": payload.session_id.as_str(),
                            "tokens": {
                                "input": payload.input_usage as f64,
                                "output": payload.output_usage as f64,
                                "cache": { "read": payload.cache_usage as f64 },
                                "contextWindow": payload.estimate_total_usage as f64,
                            },
                        },
                    }),
                })
            },
        )
        .into()
    };
    let compaction_started = {
        EventMapping::<CompactionStartedEvent>::new(
            "compaction_started",
            &["session.next.compaction.started"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &CompactionStarted| {
                Some(Notification {
                    event_type: "session.next.compaction.started",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "timestamp": now_ms(),
                        "sessionID": payload.session_id.as_str(),
                        "messageID": format!("compact-summary-{}", payload.operation_id),
                        "reason": match payload.trigger {
                            CompactTrigger::Manual => "manual",
                            CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                        },
                    }),
                })
            },
        )
        .into()
    };
    let compaction_delta = {
        EventMapping::<CompactionDeltaEvent>::new(
            "compaction_delta",
            &["session.next.compaction.delta"],
            codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
            move |payload: &CompactionDelta| {
                Some(Notification {
                    event_type: "session.next.compaction.delta",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "timestamp": now_ms(),
                        "sessionID": payload.session_id.as_str(),
                        "messageID": format!("compact-summary-{}", payload.operation_id),
                        "text": payload.text,
                    }),
                })
            },
        )
        .into()
    };
    // 排队区：入队后的全量快照与一次出队取走的条目，都是 `core-wire` 定义好的
    // `session.queued_command_*` 通知。运行时只发布领域事实，这里按会话路由。
    let queue_snapshot = EventMapping::<QueueSnapshotEvent>::new(
        "queue_snapshot",
        &["session.queued_command_snapshot"],
        codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
        move |payload| {
            let properties = &payload.properties;
            Some(Notification {
                event_type: "session.queued_command_snapshot",
                scope: NotificationScope::Session {
                    session_id: properties.session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(runtime_events::queued_command_snapshot(properties))
                    .ok()?,
            })
        },
    )
    .into();
    let queue_consumed = EventMapping::<QueueConsumedEvent>::new(
        "queue_consumed",
        &["session.queued_command_consumed"],
        codeagent_plugin_sdk_integration::sse_event_bus::EventVisibility::Workspace,
        move |payload| {
            let properties = &payload.properties;
            Some(Notification {
                event_type: "session.queued_command_consumed",
                scope: NotificationScope::Session {
                    session_id: properties.session_id.as_str().to_owned(),
                },
                parent_session_id: None,
                payload: serde_json::to_value(runtime_events::queued_command_consumed(properties))
                    .ok()?,
            })
        },
    )
    .into();
    vec![
        created,
        restored,
        closed,
        deleted,
        reply_started,
        reply_completed,
        message_created,
        message_updated,
        message_removed,
        session_reverted,
        file_history_updated,
        meta_updated,
        state_changed,
        idle,
        completed,
        failed,
        status,
        goal_updated,
        context_usage,
        compaction_started,
        compaction_delta,
        compaction_ended,
        session_compacted,
        compact_boundary,
        queue_snapshot,
        queue_consumed,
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

#[cfg(test)]
#[path = "../../tests/unit/service/public_events/tests.rs"]
mod tests;
