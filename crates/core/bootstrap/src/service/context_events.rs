//! 上下文领域事件到对外通知载荷的转换：把内部事件和会话登记数据整理成 `core-wire` 为对应
//! 事件定义的结构。这里只做字段转换。
//!
//! 事件总线随后还会在 `properties` 里附加路由字段 `directory`。它不在
//! `core-wire` 的定义里，是事件流按目录过滤事件的依据；严格按 `core-wire` 类型解码的
//! 客户端需要先去掉这个字段。
//!
//! 时间一律是 Unix 毫秒，与会话查询接口一致。

use codeagent_plugin_permission::permission_evaluate::session_permission_adapters::PERMISSION_MODE_META_NAME;
use codeagent_plugin_session_management::codeagent::session::codec;
use codeagent_plugin_session_management::codeagent::session::queries::{
    META_CUSTOM_TITLE, META_FIRST_PROMPT, META_TAG,
};
use codeagent_plugin_session_management::codeagent::session::view;
use context_management_contracts::session::Message;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::session_meta::MetaChangedEntry;
use context_management_contracts::session_slug;
use core_wire::requests::prompt::PermissionModeInput;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

/// 没有任何标题来源时的会话标题，与会话查询的标题回退链终点一致。
pub(crate) const DEFAULT_TITLE: &str = "(session)";

/// 没有多项目概念时的项目标识，与会话查询返回的 `projectID` 一致。
const PROJECT_ID: &str = "default";

/// 组装会话信息所需的登记数据。
pub(crate) struct SessionFacts {
    /// 会话的工作目录。
    pub(crate) directory: String,
    /// 创建时刻，Unix 毫秒。
    pub(crate) created_at: f64,
    /// 最近一次更新的时刻，Unix 毫秒。
    pub(crate) updated_at: f64,
}

/// 把 Unix 秒换成对外使用的毫秒。
fn unix_ms(seconds: f64) -> f64 {
    seconds * 1000.0
}

/// 当前时刻，Unix 毫秒。
pub(crate) fn now_ms() -> f64 {
    let now = OffsetDateTime::now_utc();
    unix_ms(now.unix_timestamp() as f64) + f64::from(now.nanosecond()) / 1e6
}

/// `session.created` 与 `session.updated` 的 `info`：`core-wire` 定义的会话结构。
///
/// `title` 是事件的发布方解析好的显示标题。`core-wire` 要求必填、而会话没有对应数据的字段取
///固定值：`slug` 是会话 ID 派生的短标识（[`session_slug`]），`version` 是本程序的版本号。
pub(crate) fn session_info(
    session_id: &str,
    facts: &SessionFacts,
    title: &str,
    changed: &[MetaChangedEntry],
) -> Value {
    let mut info = json!({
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
    if changed.is_empty() {
        return info;
    }
    let mut metadata = Map::new();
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
        info["metadata"] = Value::Object(metadata);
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
fn mirror_top_level_field(info: &mut Value, name: &str, text: &str) {
    if let Some((_, field)) = TOP_LEVEL_FIELD_OF.iter().find(|(key, _)| *key == name) {
        info[*field] = json!(text);
        return;
    }
    if name == PERMISSION_MODE_META_NAME
        && let Ok(mode) = serde_json::from_value::<PermissionModeInput>(json!(text))
    {
        info["permission_mode"] = json!(mode);
    }
}

/// `message.created` 与 `message.removed` 的 `info`。
///
/// 结构与 SDK 契约里的 `UserMessage` / `AssistantMessage` 一致：`id`、`sessionID`、`role` 直接放在
/// `info` 里。助手消息的 `parentID` 是它所回复的用户消息，客户端据此把回复归到对应的一轮；拿不到
/// 父消息时为 `null`。system 角色没有对应的线上结构，返回 `None`。
pub(crate) fn message_info(
    message: &Message,
    session_id: &str,
    parent_id: Option<&str>,
) -> Option<Value> {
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
    Some(json!({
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

/// `message.updated` 的 `info`：结构是 `{ type, message }`，`message` 带上这条消息的完整内容。
///
/// 客户端先靠 `message.created` 认定回复属于哪一轮，再从这条事件里取到回复正文。system 角色没有
/// 对应的线上结构，返回 `None`。
pub(crate) fn message_body_info(message: &Message, session_id: &str) -> Option<Value> {
    let role = match message {
        Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => {
            return None;
        }
        Message::User(_) | Message::Attachment(_) | Message::Extension(_) => "user",
        Message::Tool(_) => "tool",
        Message::Assistant(_) => "assistant",
    };
    let content = match message {
        Message::Attachment(_) | Message::Extension(_) => attachment_parts(session_id, message)?,
        // 内容块与转录保持同一份编码：思考块的字段是 `thinking`，工具结果用
        // `tool_use_id` / `is_error`，两处只有一个来源。
        message => message
            .blocks()
            .iter()
            .map(codec::block_value)
            .collect::<Vec<Value>>(),
    };
    Some(json!({
        "type": role,
        "message": {
            "id": message.head().id.0,
            "type": "message",
            "role": role,
            "content": content,
        },
    }))
}

/// 附件或扩展消息给界面的片段，与消息接口里的片段一致（见会话插件的 `view::attachment_parts`）；
/// 没有可显示的片段时为 `None`。
fn attachment_parts(session_id: &str, message: &Message) -> Option<Vec<Value>> {
    view::attachment_parts(session_id, message.provider()?)
}

#[cfg(test)]
#[path = "../../tests/unit/service/context_events/tests.rs"]
mod tests;
