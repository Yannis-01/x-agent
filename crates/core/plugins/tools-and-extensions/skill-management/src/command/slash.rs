//! 每个命令资产的 `/` 调用，与目录保持同步。
//!
//! 每个用户可以调用的 `.md` 命令都注册为 `/<name>`（子目录构成 `:`
//! 命名空间，因此 `team/fix.md` 对应 `/team:fix`）。调用它会将提示词
//! 正文渲染后作为用户 Turn 提交：正文中的参数占位符和内置变量在这里替换。基于轮询的同步器注册新命令、
//! 注销被删除的命令，使命令面跟随文件变化。

use codeagent_extension_assets::Shell;
use skill_command_contracts::{
    Caller, Rendering, SESSION_ID_VARIABLE, SKILL_DIR_VARIABLE, SlashCommandContext,
    SlashCommandError, SlashCommandHandler, SlashCommandResult, render, split_arguments,
};
use skill_command_contracts::{
    CommandCatalogService, SlashCommandRegistration, SlashCommandRegistryService,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct CommandInvocation {
    /// 执行正文里的内联命令；没有配置时正文原样提交。
    inline: Option<Arc<skill_command_contracts::InlineShell>>,
    /// 执行文件头写了 `context: fork` 的正文；没有配置时在当前对话中执行。
    subtasks: Option<Arc<dyn skill_command_contracts::SubtaskRunner>>,
    catalog: Arc<CommandCatalogService>,
    name: Arc<str>,
}

impl SlashCommandHandler for CommandInvocation {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            // 用户调用：文件头关闭了用户调用，或者把命令从斜杠命令中隐藏时，
            // 在这里被拒绝。文件头里的钩子随这次加载登记到会话上。
            let definition = self
                .catalog
                .load_for_session(
                    &self.name,
                    Caller::User,
                    context.directory,
                    context.session_id,
                )
                .map_err(|error| {
                    if error.is_not_invocable() {
                        SlashCommandError::NotInvocable(self.name.to_string())
                    } else {
                        SlashCommandError::Failed(self.name.to_string(), error.to_string())
                    }
                })?;
            // 记下这次使用：用户显式调用了这个命令。一分钟内重复调用只记一次。
            codeagent_extension_assets::usage::record_usage(&self.name);
            // 文件头的 `context`：写成 `fork` 时，正文交给一个独立的子代理执行，见下面
            // 的 `subtask::execute`。只有正文在当前会话里执行时，下面登记的工具规则才属于
            // 接下来的那一次运行。
            let policy = &definition.summary.fields.policy;
            let fork = policy.context == codeagent_extension_assets::RunContext::Fork;
            if !fork && let Some(session_id) = context.session_id {
                // 文件头的 `disallowed-tools`：正文作为接下来的一次运行提交，那一次运行
                // 里发给模型的工具清单不包含这些工具。
                skill_command_contracts::tool_policy::restrict(
                    session_id,
                    skill_command_contracts::tool_policy::Scope::NextRun,
                    &policy.disallowed_tools,
                );
                // 文件头的 `allowed-tools`，以及 `disallowed-tools` 里带有参数条件的写法：
                // 登记为接下来那一次运行的权限规则，等运行开始时由技能插件交给权限
                // 模块，见 `skill_command_contracts::tool_policy`。
                let (allow, deny) = skill_command_contracts::tool_policy::permission_rules(
                    &policy.allowed_tools,
                    &policy.disallowed_tools,
                );
                skill_command_contracts::tool_policy::queue_permission_rules(
                    session_id, allow, deny,
                );
            }
            // `effort` 仍需要对话运行时提供只对一次运行有效的设置。`model` 在
            // fork 派发时作为显式覆盖传递，`allowed-tools`、`disallowed-tools`、
            // `context` 和 `agent` 也已经生效。清单见
            // `codeagent_extension_assets::policy` 的说明。
            let arguments = split_arguments(raw_args);
            let command_directory = definition.directory.to_string_lossy().replace('\\', "/");
            let mut variables = vec![(SKILL_DIR_VARIABLE, command_directory.as_str())];
            if let Some(session_id) = context.session_id {
                variables.push((SESSION_ID_VARIABLE, session_id));
            }
            // 用户在 `/名称` 之后输入的内容是这次调用的参数：正文用占位符
            // 引用它们；正文没有任何占位符时，它们被附在正文之后。
            let content = render(
                &definition.content,
                &Rendering {
                    declared: &definition.summary.fields.policy.arguments,
                    arguments: &arguments,
                    raw_arguments: raw_args,
                    variables: &variables,
                },
            );
            // 正文里的内联命令在提交之前执行，输出替换命令本身。
            let content = match &self.inline {
                Some(inline) => inline
                    .expand(
                        &content,
                        definition
                            .summary
                            .fields
                            .policy
                            .shell
                            .unwrap_or(Shell::Bash),
                        &definition.directory,
                        context.session_id,
                    )
                    .await
                    .map_err(|error| {
                        SlashCommandError::Failed(self.name.to_string(), error.to_string())
                    })?,
                None => content,
            };
            // 文件头的 `context: fork` 和 `agent`：正文交给子代理执行，结果随后回到这个
            // 会话；没有会话时退回到在当前对话中执行。其他情况下正文照常提交。
            let execution = skill_command_contracts::subtask::execute(
                self.subtasks.as_deref(),
                context.session_id,
                skill_command_contracts::subtask::ForkCall {
                    fork,
                    kind: "命令",
                    name: &self.name,
                    description: &definition.summary.description,
                    agent_type: policy.agent.as_deref(),
                    model: policy.model.as_deref(),
                },
                content,
            )
            .await;
            Ok(match execution {
                skill_command_contracts::subtask::Execution::Inline(content) => {
                    SlashCommandResult::Submit(content)
                }
                skill_command_contracts::subtask::Execution::HandedOver(text) => {
                    SlashCommandResult::Text(text)
                }
            })
        })
    }
}

/// 记录当前已注册 `/` 命令的命令名，使同步器在每次轮询时
/// 只处理差异部分。
#[derive(Default)]
pub struct CommandSlashSync {
    registered: Mutex<Vec<SlashCommandRegistration>>,
    inline: Option<Arc<skill_command_contracts::InlineShell>>,
    subtasks: Option<Arc<dyn skill_command_contracts::SubtaskRunner>>,
}

impl CommandSlashSync {
    /// 创建一个还没有启动同步任务的同步器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记的斜杠命令在提交正文之前执行其中的内联命令。
    pub fn with_inline(mut self, inline: Arc<skill_command_contracts::InlineShell>) -> Self {
        self.inline = Some(inline);
        self
    }

    /// 登记的斜杠命令把文件头写了 `context: fork` 的正文交给子代理执行。
    pub fn with_subtasks(
        mut self,
        subtasks: Arc<dyn skill_command_contracts::SubtaskRunner>,
    ) -> Self {
        self.subtasks = Some(subtasks);
        self
    }

    /// 让注册表与当前目录对齐。幂等。
    ///
    /// 只读取一次目录快照：`list()` 返回的摘要已经带有描述，不再为每个名称
    /// 单独调用 `get()`。文件型 Provider 的 `get()` 每次都会重新扫描并解析
    /// 整个根目录，按名称逐个查询会让每轮同步的文件读取量随命令数平方增长。
    /// 快照由调用方在阻塞线程池上取得（见 [`Self::snapshot`]），本方法只做
    /// 内存中的对齐。
    pub fn sync(
        &self,
        registry: &SlashCommandRegistryService,
        catalog: &Arc<CommandCatalogService>,
        commands: Vec<skill_command_contracts::CommandSummary>,
    ) {
        // 只登记用户可以调用的命令：文件头关闭了用户调用，或者把命令从斜杠
        // 命令中隐藏的，都不登记。
        let mut commands: Vec<_> = commands
            .into_iter()
            .filter(|command| command.invocable_by_user())
            .map(|command| (command.name, command.description))
            .collect();
        commands.sort_by(|left, right| left.0.cmp(&right.0));
        let Ok(mut registered) = self.registered.lock() else {
            return;
        };
        registered
            .retain(|registration| commands.iter().any(|(name, _)| name == registration.name()));
        for (name, description) in &commands {
            // 描述随资产变化（编辑了 frontmatter，或项目级同名命令覆盖了
            // 用户级的）。只按名称去重会让注册表一直保留第一次注册时的
            // 描述，而执行时 handler 会重新加载正文，造成列表与实际执行不一致。
            let existing = registered
                .iter_mut()
                .find(|registration| registration.name() == name);
            match existing {
                // 名称和描述都没变：保持现有注册。
                Some(registration) if registration.description() == description => continue,
                // 描述变了：原地更新，名称始终留在注册表里。
                //
                // 不能“先注销再重新注册”：两步之间名称是空着的，而同名的技能
                // 由另一个独立的轮询任务同步，会趁这个空档把名称注册走，之后
                // 调用同一个名称执行的就是那份技能的正文。更新失败说明这条
                // 注册已被更新的注册取代，下面按新名称处理。
                Some(registration) => {
                    if registration.update_description(description) {
                        continue;
                    }
                    registered.retain(|other| other.name() != name);
                }
                None => {}
            }
            // 登记来源：`Skill` 工具和上下文列表靠它判断同名时名称归哪一方。
            match registry.register_as(
                name,
                description,
                &[],
                skill_command_contracts::SlashCommandOrigin::Command,
                Arc::new(CommandInvocation {
                    inline: self.inline.clone(),
                    subtasks: self.subtasks.clone(),
                    catalog: catalog.clone(),
                    name: Arc::from(name.as_str()),
                }),
            ) {
                Ok(registration) => registered.push(registration),
                Err(error) => {
                    agent_telemetry::event!(Warn, "command slash registration skipped");
                    tracing::warn!(command = %name, error = %error, "command slash registration skipped")
                }
            }
        }
    }
}

impl CommandSlashSync {
    /// 在阻塞线程池上读取一次目录快照。文件扫描不占 Tokio 的执行线程；
    /// 目录读不出来时返回 `None`，调用方保留上一轮的注册不动。
    pub async fn snapshot(
        catalog: Arc<CommandCatalogService>,
    ) -> Option<Vec<skill_command_contracts::CommandSummary>> {
        match tokio::task::spawn_blocking(move || catalog.list()).await {
            Ok(Ok(commands)) => Some(commands),
            Ok(Err(error)) => {
                agent_telemetry::event!(Warn, "command slash sync skipped");
                tracing::warn!(error = %error, "command slash sync skipped");
                None
            }
            Err(error) => {
                agent_telemetry::event!(Warn, "command slash sync task failed");
                tracing::warn!(error = %error, "command slash sync task failed");
                None
            }
        }
    }
}
