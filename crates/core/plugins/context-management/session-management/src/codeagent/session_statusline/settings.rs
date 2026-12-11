//! `statusLine` 配置项的声明、解析与读取。
//!
//! - 声明：配置契约里已经有 `statusLine` 的形状（`type` 固定为 `command`、`command`、可选的
//!   `padding`），但运行时没有别的插件注册它，而配置服务不返回未登记的字段，所以由本插件登记。
//! - 解析：`type` 为 `command` 且 `command` 去掉首尾空白后非空才算配置了命令，其余取值都按
//!   未配置处理。`padding` 是显示设置，响应契约没有对应字段，这里只读取与校验。
//! - 读取：按会话的工作目录绑定工作区，读取合并后的配置；`disableAllHooks` 为真时视为没有
//!   可执行的命令。工作区绑定按目录缓存，每次调用都重新读取配置，所以修改配置立即生效。
//!
//! 为了让测试不依赖真实的配置插件，读取入口是 [`StatuslineSettings`] 端口；生产实现
//! [`SettingsStatusline`] 只是 `SettingsProvider` 的一层薄包装。

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, FieldSpec, Registration, SettingsError, WorkspaceBinding, WorkspaceHandle,
};
use context_management_contracts::BoxFuture;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

/// 本插件拥有的配置字段：状态栏命令。
pub const STATUS_LINE_KEY: &str = "statusLine";

/// hook 域拥有的配置字段：停用全部 hooks 与状态栏命令的执行。
pub const DISABLE_ALL_HOOKS_KEY: &str = "disableAllHooks";

/// 配置字段的拥有者标识：注册 `FieldSpec` 时使用（插件标识，不带 `codeagent.` 前缀）。
pub const SETTINGS_OWNER: &str = "session-statusline";

/// 生效配置里的状态栏设置。
#[derive(Clone, Debug, PartialEq)]
pub struct StatusLineConfig {
    /// 要执行的命令：一行 shell 命令。
    pub command: String,
    /// 显示用的留白，由客户端读取后使用。
    pub padding: Option<f64>,
}

/// 让配置服务认识 `statusLine`：没有登记的配置项不会出现在读取结果里。
pub fn registration() -> Registration {
    Registration::new(
        SETTINGS_OWNER,
        [FieldSpec::object(STATUS_LINE_KEY).properties([
            FieldSpec::string("type").required(),
            FieldSpec::string("command").required(),
            FieldSpec::number("padding"),
        ])],
    )
}

/// 把 `statusLine` 的声明登记到配置注册表。
pub fn register_fields(registry: &ConfigSchemaRegistry) -> Result<(), SettingsError> {
    registry.register_fields(registration())
}

/// 从合并后的配置里取状态栏设置：只有 `command` 类型且命令非空才算配置了命令。
///
/// `padding` 为负数时丢弃（保留命令）：留白不可能是负的，这一个字段写错不应该让状态栏失效。
pub fn status_line_from_effective(effective: &Value) -> Option<StatusLineConfig> {
    let status_line = effective.get(STATUS_LINE_KEY)?;
    if status_line.get("type")?.as_str()? != "command" {
        return None;
    }
    let command = status_line.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return None;
    }
    let padding = status_line
        .get("padding")
        .and_then(Value::as_f64)
        .filter(|padding| padding.is_finite() && *padding >= 0.0_f64);
    Some(StatusLineConfig {
        command: command.to_owned(),
        padding,
    })
}

/// `disableAllHooks` 是否停用了状态栏命令：配置契约对这一项的说明是「停用全部 hooks 与
/// 状态栏命令的执行」。
pub fn hooks_disabled(effective: &Value) -> bool {
    effective
        .get(DISABLE_ALL_HOOKS_KEY)
        .and_then(Value::as_bool)
        == Some(true)
}

/// 状态栏配置的读取端口。
pub trait StatuslineSettings: Send + Sync {
    /// 会话工作目录下生效的状态栏设置；`None` 表示没有可执行的命令（未配置，或已被
    /// `disableAllHooks` 停用）。
    fn status_line<'a>(&'a self, directory: &'a Path) -> BoxFuture<'a, Option<StatusLineConfig>>;
}

/// 生产实现：经配置服务的 `SettingsProvider` 读取，工作区绑定按目录缓存。
#[derive(Clone)]
pub struct SettingsStatusline {
    provider: SettingsProvider,
    workspaces: Arc<Mutex<HashMap<PathBuf, BoundWorkspace>>>,
}

impl SettingsStatusline {
    /// 用配置服务提供者构造读取器。
    pub fn new(provider: SettingsProvider) -> Self {
        Self {
            provider,
            workspaces: Arc::default(),
        }
    }

    /// 取目录对应的工作区句柄；尚未绑定或绑定已失效时重新绑定。
    async fn workspace(&self, directory: &Path) -> Option<WorkspaceHandle> {
        let mut workspaces = self.workspaces.lock().await;
        if let Some(bound) = workspaces.get(directory) {
            return Some((*bound).clone());
        }
        let bound = self
            .provider
            .bind_workspace(WorkspaceBinding {
                root: directory.to_owned(),
                directory: directory.to_owned(),
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .ok()?;
        let handle = (*bound).clone();
        workspaces.insert(directory.to_owned(), bound);
        Some(handle)
    }

    /// 丢弃目录对应的工作区绑定，下次读取时重新绑定。
    async fn forget(&self, directory: &Path) {
        self.workspaces.lock().await.remove(directory);
    }
}

impl StatuslineSettings for SettingsStatusline {
    fn status_line<'a>(&'a self, directory: &'a Path) -> BoxFuture<'a, Option<StatusLineConfig>> {
        Box::pin(async move {
            let workspace = self.workspace(directory).await?;
            // 工作区绑定可能已被配置服务回收：丢弃缓存，重新绑定后再读一次。
            let read = match self.provider.read_config(&workspace, None).await {
                Ok(read) => Some(read),
                Err(SettingsError::UnknownWorkspace) => {
                    self.forget(directory).await;
                    let workspace = self.workspace(directory).await?;
                    self.provider.read_config(&workspace, None).await.ok()
                }
                Err(_) => None,
            }?;
            let ConfigRead::Workspace(view) = read else {
                return None;
            };
            let effective = serde_json::to_value(&view.effective).ok()?;
            if hooks_disabled(&effective) {
                return None;
            }
            status_line_from_effective(&effective)
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_statusline/settings_tests.rs"]
mod settings_tests;
