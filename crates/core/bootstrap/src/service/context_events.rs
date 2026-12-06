//! 上下文领域事件到对外通知载荷的转换：把内部事件和会话登记数据整理成 `core-wire` 为对应
//! 事件定义的结构。这里只做字段转换。
//!
//! 事件总线随后还会在 `properties` 里附加路由字段 `directory`。它不在
//! `core-wire` 的定义里，是事件流按目录过滤事件的依据；严格按 `core-wire` 类型解码的
//! 客户端需要先去掉这个字段。
//!
//! 时间一律是 Unix 毫秒，与会话查询接口一致。

use codeagent_plugin_permission::permission_evaluate::session_permission_adapters::PERMISSION_MODE_META_NAME;
use codeagent_plugin_session_management::codeagent::session::queries::{
    META_CUSTOM_TITLE, META_FIRST_PROMPT, META_TAG,
};
use context_management_contracts::session::session_meta::MetaChangedEntry;
use context_management_contracts::session::{Message, MessageBlock, MessageRole};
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
/// 固定值：`slug` 使用会话 ID，`version` 是本程序的版本号。
///
/// `changed` 是本次提交的元数据变更（`session.created` 传空切片）。变更按字段名写进
/// `metadata`：它是 `core-wire` 的开放 map，新增的元数据键不需要扩展契约。已知键另外镜像到
/// `core-wire` 已有的顶层字段（见 [`TOP_LEVEL_FIELD_OF`]），没有对应字段的键只留在
/// `metadata` 里，以后也不再为它们新增字段。
///
/// 通知带的是**变更**而不是全量快照：客户端按字段合并，不要用 `info` 整体覆盖缓存的会话。
pub(crate) fn session_info(
    session_id: &str,
    facts: &SessionFacts,
    title: &str,
    changed: &[MetaChangedEntry],
) -> Value {
    let mut info = json!({
        "id": session_id,
        "slug": session_id,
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
        // 墓碑（`value` 为 `None`）表示该键已被删除：合并型客户端要的是“没有这个键”。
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

/// `message.created` 与 `message.removed` 的 `info`：消息角色与消息本体。
///
/// 结构是 `{ type, message }`：`type` 是角色，`message` 是进入视图的那条消息，`content` 按块
/// 展开成带类型标签的数组。system 角色没有对应的线上结构，返回 `None`。
pub(crate) fn message_info(message: &Message) -> Option<Value> {
    let role = match message.role {
        MessageRole::System => return None,
        MessageRole::User => "user",
        MessageRole::Tool => "tool",
        MessageRole::Assistant => "assistant",
    };
    let content: Vec<Value> = message
        .content
        .iter()
        .map(|block| match block {
            MessageBlock::Text(text) => json!({ "type": "text", "text": text }),
            MessageBlock::Thinking(text) => json!({ "type": "thinking", "text": text }),
            MessageBlock::ToolUse { id, name, input } => json!({
                "type": "tool_use",
                "id": id.0,
                "name": name,
                "input": input,
            }),
            MessageBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => json!({
                "type": "tool_result",
                "toolUseID": tool_use_id.0,
                "content": content,
                "isError": is_error,
            }),
            MessageBlock::Image(source) => json!({ "type": "image", "source": source }),
            MessageBlock::Document(source) => json!({ "type": "document", "source": source }),
            MessageBlock::Attachment(value) => json!({ "type": "attachment", "value": value }),
            MessageBlock::Extension(value) => json!({ "type": "extension", "value": value }),
        })
        .collect();
    Some(json!({
        "type": role,
        "message": {
            "id": message.id.0,
            "type": "message",
            "role": role,
            "content": content,
            "model": message.model_response_id,
            "stop_reason": message.stop_reason,
        },
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/service/context_events/tests.rs"]
mod context_events_tests;
