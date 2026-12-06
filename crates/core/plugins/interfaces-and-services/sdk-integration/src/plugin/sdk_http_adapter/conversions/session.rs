//! 会话接口的 v2 转发规则。会话数据由会话模块的 v1 端点处理，这里只转换地址和响应外形。

use super::super::{ForwardRoute, json};
use agent_plugin_http::Method;
use core_wire::{requests::prompt::PermissionModeInput, responses::session::Session};
use serde::Deserialize;
use std::collections::BTreeMap;

pub(super) fn register(routes: &mut Vec<ForwardRoute>) {
    routes.push(update());
}

/// `session.update`：v2 地址转给会话模块的 v1 端点，请求正文原样传递。
pub fn update() -> ForwardRoute {
    let mut route = ForwardRoute::alias(
        Method::PATCH,
        "/api/v2/session/{sessionID}",
        Method::PATCH,
        "/api/v1/session/{sessionID}",
    );
    route.response = Some(|response| Box::pin(json::sdk_json_ok(response, update_to_sdk, None)));
    route
}

/// 会话模块返回的会话，字段名与 v1 接口一致。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalSession {
    id: String,
    #[serde(default)]
    project_id: String,
    #[serde(default)]
    directory: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    metadata: Option<BTreeMap<String, serde_json::Value>>,
    time: LocalSessionTime,
    #[serde(default, rename = "permission_mode")]
    permission_mode: Option<PermissionModeInput>,
}

#[derive(Deserialize)]
struct LocalSessionTime {
    created: f64,
}

/// 按 v2 的会话定义补齐必填字段；v1 没有的信息留空，权限模式保留会话模块返回的实际生效值。
fn update_to_sdk(local: LocalSession) -> Session {
    let mut value = serde_json::Map::new();
    value.insert("id".into(), local.id.into());
    value.insert("slug".into(), String::new().into());
    value.insert("projectID".into(), local.project_id.into());
    value.insert("directory".into(), local.directory.into());
    if let Some(parent) = local.parent_id {
        value.insert("parentID".into(), parent.into());
    }
    value.insert("title".into(), local.title.unwrap_or_default().into());
    value.insert("version".into(), local.version.unwrap_or_default().into());
    if let Some(metadata) = local.metadata {
        value.insert(
            "metadata".into(),
            serde_json::Value::Object(metadata.into_iter().collect()),
        );
    }
    value.insert(
        "time".into(),
        serde_json::json!({ "created": local.time.created }),
    );
    if let Some(mode) = local.permission_mode {
        value.insert(
            "permission_mode".into(),
            serde_json::to_value(mode).expect("permission mode serializes"),
        );
    }
    serde_json::from_value(serde_json::Value::Object(value)).unwrap_or_else(|error| {
        panic!("the session module response must fit the v2 session definition: {error}")
    })
}
