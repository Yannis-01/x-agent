//! 统一事件外层上与会话归属相关的读取辅助。
//!
//! `session-management` 组件发布的通知事件 `Args` 都是 [`EventEnvelope<P>`]：会话归属写在外层
//! `session_id`，业务属性 `P` 不再重复会话标识。订阅方通过 [`SessionEventEnvelope::session_id`]
//! 取回类型化会话，不必各自把外层字符串转成 `SessionId`。

use core_contracts::SessionId;
use core_domain_events::EventEnvelope;
use std::collections::BTreeMap;

/// 从带统一外层的事件读取类型化会话标识。
pub trait SessionEventEnvelope {
    /// 外层填写的会话标识；发布方没有填写时为空标识。
    fn session_id(&self) -> SessionId;
}

impl<P> SessionEventEnvelope for EventEnvelope<P> {
    fn session_id(&self) -> SessionId {
        self.session_id
            .as_deref()
            .map_or_else(SessionId::default, SessionId::new)
    }
}

/// 信封 meta 上携带会话事实的标签名。
///
/// 发布 `session.updated` 增量（元数据变更与上下文用量）的信封在构造前取好这些事实写进
/// 外层标签，读侧翻译 `info` 时带出；没有的事实不写标签。
pub mod session_facts_tags {
    /// 会话登记的工作目录（`info.directory`）。
    pub const DIRECTORY: &str = "session_directory";
    /// 会话创建时刻，Unix 毫秒（`info.time.created`）。
    pub const CREATED_AT: &str = "session_created_at";
    /// 父会话标识（`info.parentID`）。
    pub const PARENT_SESSION_ID: &str = "session_parent_id";
    /// 父子关系形态（`info.parentType`），值是形态的序列化取值。
    pub const PARENT_TYPE: &str = "session_parent_type";
    /// 最近一次对外发布的显示标题（`info.title`）：关闭/删除通知据此补齐标题，
    /// 没有发布过标题时不写标签，读侧用默认标题。
    pub const TITLE: &str = "session_title";
}

/// 信封 meta 上携带消息归属事实的标签名。
///
/// `message.created` / `message.updated` 的父消息（`info.parentID`）是跨事件事实
/// （上一条用户输入或工具结果），发布方在构造信封前查登记表写进外层标签，读侧带出。
pub mod message_facts_tags {
    /// 助手消息的父消息标识（`info.parentID`）。
    pub const PARENT_MESSAGE_ID: &str = "message_parent_id";
}

/// 组装会话事实标签：缺省的事实（目录未知、无父会话）不写对应键。
pub fn build_session_facts_tags(
    directory: Option<&str>,
    created_at_ms: Option<u64>,
    parent_session_id: Option<&str>,
    parent_type: Option<&str>,
) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    if let Some(directory) = directory {
        tags.insert(
            session_facts_tags::DIRECTORY.to_owned(),
            directory.to_owned(),
        );
    }
    if let Some(created_at) = created_at_ms {
        tags.insert(
            session_facts_tags::CREATED_AT.to_owned(),
            created_at.to_string(),
        );
    }
    if let Some(parent) = parent_session_id {
        tags.insert(
            session_facts_tags::PARENT_SESSION_ID.to_owned(),
            parent.to_owned(),
        );
    }
    if let Some(parent_type) = parent_type {
        tags.insert(
            session_facts_tags::PARENT_TYPE.to_owned(),
            parent_type.to_owned(),
        );
    }
    tags
}
