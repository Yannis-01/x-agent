//! CodeAgent Tool 插件目录。
//!
//! 本 Crate 只负责工具描述、注册和受控调用，不负责权限判定或执行器隔离。

mod plugin;
pub use plugin::{
    TEXT_OPERATIONS, TextToolCatalog, TextToolCatalogPlugin, TextToolDefinition, ToolCatalogPlugin,
    ToolGatewayPlugin, ToolGatewayService, text_tool_name,
};

use std::{collections::BTreeMap, sync::Arc};
use thiserror::Error;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolDescriptor {
    pub name: String,
    pub version: String,
    pub schema: String,
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum ToolCatalogError {
    #[error("tool name cannot be blank")]
    BlankName,
    #[error("tool {0} is already registered")]
    Duplicate(String),
    #[error("tool {0} is not registered")]
    NotFound(String),
    #[error("tool invocation failed: {0}")]
    InvocationFailed(String),
}

type Handler = Arc<dyn Fn(String) -> Result<String, String> + Send + Sync>;

struct RegisteredTool {
    descriptor: ToolDescriptor,
    handler: Handler,
}

/// 工具目录只保存可发现的描述和显式注入的处理函数。
#[derive(Default)]
pub struct ToolCatalog {
    tools: BTreeMap<String, RegisteredTool>,
}

impl ToolCatalog {
    /// 注册工具。副作用授权由上层 Gateway 在调用前完成。
    pub fn register<F>(
        &mut self,
        descriptor: ToolDescriptor,
        handler: F,
    ) -> Result<(), ToolCatalogError>
    where
        F: Fn(String) -> Result<String, String> + Send + Sync + 'static,
    {
        if descriptor.name.trim().is_empty() {
            return Err(ToolCatalogError::BlankName);
        }
        if self.tools.contains_key(&descriptor.name) {
            return Err(ToolCatalogError::Duplicate(descriptor.name));
        }
        self.tools.insert(
            descriptor.name.clone(),
            RegisteredTool {
                descriptor,
                handler: Arc::new(handler),
            },
        );
        Ok(())
    }

    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.tools
            .values()
            .map(|tool| tool.descriptor.clone())
            .collect()
    }

    pub fn invoke(&self, name: &str, input: String) -> Result<String, ToolCatalogError> {
        let tool = self
            .tools
            .get(name)
            .ok_or_else(|| ToolCatalogError::NotFound(name.to_owned()))?;
        (tool.handler)(input).map_err(ToolCatalogError::InvocationFailed)
    }
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
mod file_system;
pub use file_system::FileSystemClient;
