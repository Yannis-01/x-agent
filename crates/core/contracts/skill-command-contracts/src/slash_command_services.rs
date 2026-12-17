//! 斜杠命令注册表的 Cordis Service 槽。
//!
//! 功能插件在此注册命令；TUI/HTTP 适配层通过同一个 Service 分发。
//! 注册表本身不实现业务命令；斜杠命令插件在激活时只登记一条内置的 `/reload`。

use crate::slash_command::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
    valid_command_name,
};
use cordis_rs::{Event, Service};
use std::{future::Future, pin::Pin, sync::Arc};

/// 斜杠命令内容提交前的挂点，事件名是 `slash.before_submit`。
///
/// 处理程序已经把命令展开成最终内容，注册表在把内容交给调用方之前发出这个挂点。
/// 监听方可以改写这段内容，返回值就是最终提交的内容。旧 CodeAgent 的
/// `command.execute.before` 就是在这个时机触发，扩展因此能读到并改写展开结果。
pub struct SlashCommandBeforeSubmitEvent;

impl Event for SlashCommandBeforeSubmitEvent {
    const NAME: &'static str = "slash.before_submit";
    type Args = Arc<SlashCommandBeforeSubmitArgs>;
    type Output = String;
}

/// 发起挂点时交给监听方的信息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlashCommandBeforeSubmitArgs {
    /// 命令名，不带开头的 `/`。
    pub name: String,
    /// 原始参数串，没有参数时是空串。
    pub raw_args: String,
    /// 发起这次调用的会话；不是由会话发起时为空。
    pub session_id: Option<String>,
    /// 这次调用对应的工作目录；`None` 表示进程的当前工作目录。
    pub directory: Option<String>,
    /// 处理程序展开后的内容，也就是将要提交给模型的部分。
    pub content: String,
}

/// 一条已注册命令的公开描述，用于帮助和补全。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlashCommandDescriptor {
    /// 命令的名称，用户输入 `/名称` 时使用。
    pub name: String,
    /// 描述，显示在补全列表中。
    pub description: String,
    /// 别名；它们与 `name` 指向同一个处理程序。
    pub aliases: Vec<String>,
    /// 这条注册由哪一类来源登记，见 [`SlashCommandOrigin`]。
    pub origin: SlashCommandOrigin,
}

/// 一条斜杠命令注册的来源。
///
/// 技能和命令可能同名，注册表只保留先注册的那一个。需要按名称加载资产的
/// 调用方（例如 `Skill` 工具）必须知道名称最终归哪一方，才能加载与注册表
/// 列出的同一份正文。来源在注册时登记并由注册表原样保存，比事后比较描述
/// 可靠：同名的技能和命令可以写下相同的描述，描述也会被单独修改。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SlashCommandOrigin {
    /// 由技能目录登记的文件型技能。
    Skill,
    /// 由命令目录登记的文件型提示词命令。
    Command,
    /// 其他插件登记的命令，来源不由本契约区分。
    #[default]
    Other,
}

impl SlashCommandOrigin {
    /// 来源的标识，用在接口和日志中。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Command => "command",
            Self::Other => "other",
        }
    }
}

/// 斜杠命令注册表的后端：登记命令，并按名称分派调用。
/// [`SlashCommandRegistryService`] 把它发布为一个服务。
pub trait SlashCommandRegistryBackend: Send + Sync + 'static {
    /// 以 `name` 注册；别名解析到同一个 handler。返回用于陈旧安全移除的
    /// 代次令牌。来源按 [`SlashCommandOrigin::Other`] 登记。
    fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError> {
        self.register_as(
            name,
            description,
            aliases,
            SlashCommandOrigin::Other,
            handler,
        )
    }
    /// 与 [`Self::register`] 相同，另外登记这条注册的来源。
    fn register_as(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        origin: SlashCommandOrigin,
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<u64, SlashCommandError>;
    /// 移除精确匹配的那条注册。代次令牌用于防止陈旧句柄误删同一名称下
    /// 更新的命令。
    fn unregister(&self, name: &str, aliases: &[String], generation: u64);
    /// 原地更新一条注册的描述，名称和处理器保持不变。
    ///
    /// 更新描述不能通过“注销再注册”完成：两步之间名称在注册表里是空着的，
    /// 同名的另一方（例如与技能同名的命令）由独立的任务同步，会趁这个空档
    /// 把名称注册走，之后调用同一个名称就会执行另一份正文。
    ///
    /// 只有当该名称仍属于 `generation` 这一代注册时才更新；名称已被别的注册
    /// 占用时返回 `false`，调用方据此决定是否重新注册。
    fn update_description(&self, name: &str, generation: u64, description: &str) -> bool;
    /// 退役这份注册表：之后不再受理新的注册和调用，已有的注册全部摘除，
    /// 并等已经被接纳的调用结束。
    ///
    /// 发布服务的插件在退役时要调用它。撤回服务发布只能让新的调用方找不到
    /// 服务，已经拿到服务引用的调用方仍然可以调用，贡献方手里的注册句柄也
    /// 仍然有效；不退役的话，这份注册表会在插件停止后继续受理新调用。
    ///
    /// 摘除条目并不会让已经开始执行的处理程序停下来：它们由各调用方的 Future
    /// 持有。所以本方法在关闭接纳之后会等待这些处理程序结束，返回时可以确认
    /// 没有任何处理程序仍在运行。它不会取消这些调用。
    /// 重复调用是安全的。
    fn retire(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
    /// 列出全部已登记的命令。
    fn list(&self) -> Vec<SlashCommandDescriptor>;
    /// 按名称执行一次调用。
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
    /// 登记时使用的名称。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 注册时使用的描述。同步器用它判断资产描述是否已经变化、是否需要
    /// 更新。
    pub fn description(&self) -> &str {
        &self.description
    }

    /// 原地更新这条注册的描述，名称和处理器保持不变，名称的归属不会出现空档。
    ///
    /// 返回 `false` 表示名称已不再属于这条注册（已被更新的注册取代），
    /// 此时描述没有被更新，调用方应放弃这个句柄。
    pub fn update_description(&mut self, description: &str) -> bool {
        if self
            .backend
            .update_description(&self.name, self.generation, description)
        {
            self.description = description.to_owned();
            true
        } else {
            false
        }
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
/// 发布到服务总线上的斜杠命令注册表，其他插件通过它登记和调用命令。
pub struct SlashCommandRegistryService(Arc<dyn SlashCommandRegistryBackend>);

impl SlashCommandRegistryService {
    /// 用给定的后端创建服务。
    pub fn new(backend: impl SlashCommandRegistryBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 以 `name` 登记一个命令；各个别名解析到同一个处理程序。
    pub fn register(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        handler: Arc<dyn SlashCommandHandler>,
    ) -> Result<SlashCommandRegistration, SlashCommandError> {
        self.register_as(
            name,
            description,
            aliases,
            SlashCommandOrigin::Other,
            handler,
        )
    }

    /// 与 [`Self::register`] 相同，另外登记这条注册的来源。
    pub fn register_as(
        &self,
        name: &str,
        description: &str,
        aliases: &[&str],
        origin: SlashCommandOrigin,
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
        let generation = self
            .0
            .register_as(name, description, aliases, origin, handler)?;
        Ok(SlashCommandRegistration {
            backend: self.0.clone(),
            name: name.to_owned(),
            description: description.to_owned(),
            aliases: aliases.iter().map(|alias| alias.to_string()).collect(),
            generation,
        })
    }

    /// 退役这份注册表，等待已被接纳的调用结束。见
    /// [`SlashCommandRegistryBackend::retire`]。
    pub async fn retire(&self) {
        self.0.retire().await;
    }

    /// 列出全部已登记的命令。
    pub fn list(&self) -> Vec<SlashCommandDescriptor> {
        self.0.list()
    }

    /// 名称当前在注册表里的来源；未注册时为 `None`。
    ///
    /// 这是“同名时归哪一方”的唯一依据。注册表只保留先注册的那一条，
    /// 所以它登记的来源就是实际会被执行的那一方。
    pub fn origin_of(&self, name: &str) -> Option<SlashCommandOrigin> {
        self.0
            .list()
            .into_iter()
            .find(|command| command.name == name)
            .map(|command| command.origin)
    }

    /// 按名称执行一次调用。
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
