//! 语言服务器的定义：启动命令、扩展名映射和初始化选项。

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

/// 一台内置语言服务器插件。内置插件没有安装目录，定义随程序发布。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct BuiltinServerPlugin {
    /// 插件名；启用状态按 `名称@builtin` 记录在设置里。
    pub name: String,
    /// 展示给用户的安装说明。
    pub description: String,
    /// 插件携带的服务器，按服务器名排列。
    pub lsp_servers: BTreeMap<String, ServerDefinition>,
}

/// 一台语言服务器的定义。字段与 CLI 的 `lsp-plugin-cac.json` 一致。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerDefinition {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// 扩展名到语言标识，扩展名带前导的点。
    pub extension_to_language: BTreeMap<String, String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub initialization_options: Option<serde_json::Value>,
    /// 握手超时，单位毫秒；没有给出时使用宿主的默认值。
    #[serde(default)]
    pub startup_timeout: Option<u64>,
}

impl ServerDefinition {
    /// 握手超时；定义里没有给出时用 `fallback`。
    #[must_use]
    pub fn startup_timeout(&self, fallback: Duration) -> Duration {
        self.startup_timeout
            .map(Duration::from_millis)
            .unwrap_or(fallback)
    }
}

/// 一台服务器的标识：它属于哪个插件，以及它在插件里的名字。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerId {
    pub plugin: String,
    pub server: String,
}

impl ServerId {
    /// 这台服务器所属插件在设置里的标识，形式是 `名称@builtin`。
    #[must_use]
    pub fn setting_key(&self) -> String {
        format!("{}@builtin", self.plugin)
    }
}

/// 一次启动请求：哪台服务器，在哪个目录下运行。
#[derive(Clone, Debug, PartialEq)]
pub struct ServerRequest {
    pub id: ServerId,
    pub definition: ServerDefinition,
    pub directory: PathBuf,
}
