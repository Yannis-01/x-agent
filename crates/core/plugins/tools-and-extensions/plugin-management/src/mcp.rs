//! 插件携带的 MCP 服务器：声明的读取，以及登记到 MCP 模块时使用的名称和配置。
//!
//! 服务器来自两个位置，清单里的声明覆盖插件根目录 `.mcp.json` 里的同名服务器：
//!
//! * 插件根目录的 `.mcp.json`；
//! * 清单的 `mcpServers` 字段：直接写出的对象，或者一个或多个 `.mcp.json` 文件的
//!   路径。
//!
//! 文件格式与 MCP 模块读取的配置相同。本地进程类型的服务器可以不写 `type`。
//!
//! 登记到 MCP 模块时，服务器名加上 `plugin:插件名:` 前缀，只在运行时保存，不写入
//! 任何设置文件。配置里可以用 `${CODEAGENT3_PLUGIN_ROOT}`（插件的安装目录）和
//! `${CODEAGENT3_PLUGIN_DATA}`（插件的数据目录）引用插件自己的位置；这两个变量
//! 也会提供给本地进程类型的服务器。

use crate::providers::PluginInstance;
use mcp_contracts::{
    McpAddRequest, McpAddSource, McpScope, McpServerStatus, McpToolOverride, McpTransportConfig,
};
use plugin_management_contracts::{McpServersDeclaration, PluginManifest};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 登记到 MCP 模块的服务器名的前缀，完整的形式是 `plugin:插件名:服务器名`。
const NAME_PREFIX: &str = "plugin";
/// 配置里引用插件安装目录的变量。第二个是设计文档里列出的另一个名字。
const ROOT_VARIABLES: [&str; 2] = ["CODEAGENT3_PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT"];
/// 配置里引用插件数据目录的变量。
const DATA_VARIABLE: &str = "CODEAGENT3_PLUGIN_DATA";
/// 配置里没有写 `type` 时按本地进程处理。
const DEFAULT_TYPE: &str = "stdio";
/// 插件根目录下默认的服务器配置文件。
const MCP_FILE: &str = ".mcp.json";

/// 一个插件的 MCP 服务器声明：服务器名到它的原始配置。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpDeclarations {
    servers: BTreeMap<String, serde_json::Value>,
}

/// 配置里的变量所指向的两个目录。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginDirectories {
    /// 插件的安装目录。
    pub root: PathBuf,
    /// 插件的数据目录，各个版本共用。
    pub data: PathBuf,
}

impl PluginDirectories {
    /// 一个已启用插件的两个目录。
    pub fn of(config: &crate::config::PluginConfig, instance: &PluginInstance) -> Self {
        Self {
            root: instance.root.clone(),
            data: config.data_dir(&instance.marketplace, &instance.manifest.name),
        }
    }
}

impl McpDeclarations {
    /// 读取一个插件的声明。位置不存在或者文件不是对象时，它不提供任何服务器。
    pub fn load(root: &Path, manifest: &PluginManifest) -> Self {
        let mut servers = BTreeMap::new();
        let mut read = |file: PathBuf| {
            let Ok(text) = std::fs::read_to_string(&file) else {
                return;
            };
            if let Ok(declared) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&text)
            {
                servers.extend(declared);
            }
        };
        read(root.join(MCP_FILE));
        match &manifest.mcp_servers {
            None => (),
            Some(McpServersDeclaration::File(path)) => read(root.join(path)),
            Some(McpServersDeclaration::Files(paths)) => {
                for path in paths {
                    read(root.join(path));
                }
            }
            Some(McpServersDeclaration::Inline(declared)) => servers.extend(declared.clone()),
        }
        Self { servers }
    }

    /// 服务器的名称，不带插件前缀，按名称排序。
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.servers.keys().map(String::as_str)
    }

    /// 一台服务器登记到 MCP 模块时使用的名称。
    pub fn registered_name(plugin: &str, server: &str) -> String {
        format!("{NAME_PREFIX}:{plugin}:{server}")
    }

    /// 把一台服务器的配置换成 MCP 模块使用的传输参数，并把变量换成实际的目录。
    ///
    /// # Errors
    ///
    /// 没有这台服务器，或者配置不符合 MCP 模块的要求时返回原因。
    pub fn transport(
        &self,
        server: &str,
        directories: &PluginDirectories,
    ) -> Result<(McpTransportConfig, Vec<McpToolOverride>), String> {
        let Some(raw) = self.servers.get(server) else {
            return Err("the plugin does not declare this server".to_owned());
        };
        let serde_json::Value::Object(fields) = raw else {
            return Err("the server entry must be an object".to_owned());
        };
        let mut fields = fields.clone();
        fields
            .entry("type")
            .or_insert_with(|| serde_json::Value::String(DEFAULT_TYPE.to_owned()));
        let config = substitute(&serde_json::Value::Object(fields), directories);
        let transport = serde_json::from_value::<McpTransportConfig>(config.clone())
            .map_err(|error| format!("the transport configuration is invalid: {error}"))?;
        let tool_overrides = match config.get("tools") {
            None => Vec::new(),
            Some(tools) => serde_json::from_value::<Vec<McpToolOverride>>(tools.clone())
                .map_err(|error| format!("\"tools\" is invalid: {error}"))?,
        };
        Ok((with_directories(transport, directories), tool_overrides))
    }
}

/// 把一台服务器登记到 MCP 模块。它只在运行时保存，不写入任何设置文件；连接
/// 失败不返回错误，而是体现在返回的状态里。
///
/// # Errors
///
/// 服务器的配置不合法，或者 MCP 模块拒绝了这次登记时返回错误。
pub async fn register(
    mcp: &mcp_contracts::McpService,
    name: &str,
    transport: McpTransportConfig,
    tool_overrides: Vec<McpToolOverride>,
) -> Result<McpServerStatus, mcp_contracts::McpError> {
    let outcome = mcp
        .add(McpAddRequest {
            name: name.to_owned(),
            source: McpAddSource::Config {
                transport,
                tool_overrides,
            },
            scope: None,
            overwrite: true,
            persist: false,
            session_id: None,
        })
        .await?;
    Ok(outcome.status)
}

/// 在 MCP 模块里移除一台由插件登记的服务器。服务器已经不在时视为成功。
///
/// # Errors
///
/// MCP 模块无法完成这次移除时返回错误。
pub async fn unregister(
    mcp: &mcp_contracts::McpService,
    name: &str,
) -> Result<(), mcp_contracts::McpError> {
    match mcp.remove(name, Some(McpScope::Dynamic)).await {
        Ok(_) => Ok(()),
        Err(mcp_contracts::McpError::NotFound(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

/// 把配置里的变量换成实际的目录。
fn substitute(value: &serde_json::Value, directories: &PluginDirectories) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => {
            serde_json::Value::String(substitute_text(text, directories))
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| substitute(item, directories))
                .collect(),
        ),
        serde_json::Value::Object(fields) => serde_json::Value::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), substitute(value, directories)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn substitute_text(text: &str, directories: &PluginDirectories) -> String {
    let root = directories.root.to_string_lossy().into_owned();
    let data = directories.data.to_string_lossy().into_owned();
    let mut text = text.to_owned();
    for variable in ROOT_VARIABLES {
        text = text.replace(&format!("${{{variable}}}"), &root);
    }
    text.replace(&format!("${{{DATA_VARIABLE}}}"), &data)
}

/// 把插件的位置作为环境变量提供给本地进程类型的服务器，配置里显式写出的值
/// 保留不变。
fn with_directories(
    mut transport: McpTransportConfig,
    directories: &PluginDirectories,
) -> McpTransportConfig {
    if let McpTransportConfig::Stdio { env, .. } = &mut transport {
        let root = directories.root.to_string_lossy().into_owned();
        let data = directories.data.to_string_lossy().into_owned();
        env.entry(ROOT_VARIABLES[0].to_owned()).or_insert(root);
        env.entry(DATA_VARIABLE.to_owned()).or_insert(data);
    }
    transport
}

#[cfg(test)]
#[path = "../tests/unit/mcp/tests.rs"]
mod tests;
