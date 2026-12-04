//! 斜杠命令注册表的 Cordis Service 槽。
//!
//! 功能插件在此注册命令；TUI/HTTP 适配层通过同一个 Service 分发。
//! 注册表本身不拥有任何命令实现。

use crate::slash_command::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
    valid_command_name,
};
use cordis_rs::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// 一条已注册命令的公开描述，用于帮助和补全。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlashCommandDescriptor {
    pub name: String,
    pub description: String,
    pub aliases: Vec<String>,
}

pub trait SlashCommandRegistryBackend: Send + Sync + 'static {
    /// 以 `name` 注册；别名解析到同一个 handler。返回用于陈旧安全移除的
    /// 代次令牌。
    fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError>;
    /// 移除精确匹配的那条注册。代次令牌用于防止陈旧句柄误删同一名称下
    /// 更新的命令。
    fn unregister(&self, name: &str, aliases: &[String], generation: u64);
    fn list(&self) -> Vec<SlashCommandDescriptor>;
    fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>;
}

/// 句柄 drop 时会注销对应的命令及其别名。把句柄保存在所属插件的
/// 代次清理中，命令的生命周期就与贡献它的插件绑定在一起。
pub struct SlashCommandRegistration {
    backend: Arc<dyn SlashCommandRegistryBackend>,
    name: String,
    description: String,
    aliases: Vec<String>,
    generation: u64,
}

impl SlashCommandRegistration {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 注册时使用的描述。同步器用它判断资产描述是否已经变化、是否需要
    /// 重新注册。
    pub fn description(&self) -> &str {
        &self.description
    }

    /// 本次注册的代次令牌，用于陈旧句柄的安全诊断。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 仅测试使用：构造一个陈旧句柄，用于证明旧代次无法移除
    /// 更新的注册。不属于面向插件作者的公开接口。
    #[doc(hidden)]
    pub fn stale(backend: &SlashCommandRegistryService, name: &str, generation: u64) -> Self {
        Self {
            backend: backend.0.clone(),
            name: name.to_owned(),
            description: String::new(),
            aliases: Vec::new(),
            generation,
        }
    }
}

impl Drop for SlashCommandRegistration {
    fn drop(&mut self) {
        self.backend
            .unregister(&self.name, &self.aliases, self.generation);
    }
}

#[derive(Clone)]
pub struct SlashCommandRegistryService(Arc<dyn SlashCommandRegistryBackend>);

impl SlashCommandRegistryService {
    pub fn new(backend: impl SlashCommandRegistryBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<SlashCommandRegistration, SlashCommandError> {
        if !valid_command_name(name) {
            return Err(SlashCommandError::InvalidName(name.to_owned()));
        }
        for alias in aliases {
            if !valid_command_name(alias) {
                return Err(SlashCommandError::InvalidName(alias.to_string()));
            }
        }
        let generation = self.0.register(name, description, aliases, handler)?;
        Ok(SlashCommandRegistration {
            backend: self.0.clone(),
            name: name.to_owned(),
            description: description.to_owned(),
            aliases: aliases.iter().map(|alias| alias.to_string()).collect(),
            generation,
        })
    }

    pub fn list(&self) -> Vec<SlashCommandDescriptor> {
        self.0.list()
    }

    pub async fn dispatch<'a>(
        &'a self,
        name: &'a str,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Result<SlashCommandResult, SlashCommandError> {
        self.0.dispatch(name, raw_args, context).await
    }

    /// 分发一行原始的 `/name args`。非斜杠输入会被拒绝。
    pub async fn dispatch_line<'a>(
        &'a self,
        line: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Result<SlashCommandResult, SlashCommandError> {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('/') else {
            return Err(SlashCommandError::InvalidArgument(
                trimmed.to_owned(),
                "expected a /command".to_owned(),
            ));
        };
        let (name, raw_args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let name = name.trim();
        if name.is_empty() {
            return Err(SlashCommandError::InvalidArgument(
                trimmed.to_owned(),
                "missing command name".to_owned(),
            ));
        }
        self.dispatch(name, raw_args.trim_start(), context).await
    }
}

impl Service for SlashCommandRegistryService {
    const NAME: &'static str = "codeagent.slash-command.registry";
}
