//! 每个技能的 `/` 调用，与目录保持同步。
//!
//! 每个用户可以调用的已启用技能都在共享的斜杠注册表中注册为 `/<skillname>`。
//! 调用它会将技能正文渲染后作为用户 Turn 提交：正文中的参数占位符和内置
//! 变量在这里替换。基于轮询的同步器注册新技能、注销被删除的技能，使命令面
//! 无需重启即可跟随文件变化。

use codeagent_extension_assets::Shell;
use skill_command_contracts::{
    Caller, SkillCatalogService, SlashCommandRegistration, SlashCommandRegistryService,
};
use skill_command_contracts::{
    Rendering, SESSION_ID_VARIABLE, SKILL_DIR_VARIABLE, SlashCommandContext, SlashCommandError,
    SlashCommandHandler, SlashCommandResult, render, split_arguments,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct SkillInvocation {
    /// 执行正文里的内联命令；没有配置时正文原样提交。
    inline: Option<Arc<skill_command_contracts::InlineShell>>,
    /// 执行文件头写了 `context: fork` 的正文；没有配置时在当前对话中执行。
    subtasks: Option<Arc<dyn skill_command_contracts::SubtaskRunner>>,
    catalog: Arc<SkillCatalogService>,
    name: Arc<str>,
}

impl SlashCommandHandler for SkillInvocation {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            // 用户调用：状态为 `off` 的技能，以及文件头关闭了用户调用的技能，
            // 都在这里被拒绝。文件头里的钩子随这次加载登记到会话上。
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
            // 记下这次使用：用户显式调用了这个技能。一分钟内重复调用只记一次。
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
            // TODO(其他模块)：`policy` 里的 `model`、`effort` 已经解析，但要让它们生效，
            // 需要对话运行时提供只对一次运行有效的设置。`allowed-tools`、
            // `disallowed-tools`、`context` 和 `agent` 已经生效，见这里和下面。清单见
            // `codeagent_extension_assets::policy` 的说明。
            let arguments = split_arguments(raw_args);
            let skill_directory = definition.directory.to_string_lossy().replace('\\', "/");
            let mut variables = vec![(SKILL_DIR_VARIABLE, skill_directory.as_str())];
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
                    kind: "技能",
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

/// 记录当前已注册命令的技能名，使同步器在每次轮询时
/// 只处理差异部分。
#[derive(Default)]
pub struct SkillSlashSync {
    registered: Mutex<Vec<SlashCommandRegistration>>,
    inline: Option<Arc<skill_command_contracts::InlineShell>>,
    subtasks: Option<Arc<dyn skill_command_contracts::SubtaskRunner>>,
    builtin: Option<Arc<dyn crate::builtin::BuiltinSkills>>,
}

impl SkillSlashSync {
    /// 创建一个还没有启动同步任务的同步器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 让内置技能在成为斜杠命令时带上它们的别名。
    pub fn with_builtin(mut self, builtin: Arc<dyn crate::builtin::BuiltinSkills>) -> Self {
        self.builtin = Some(builtin);
        self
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
    /// 单独调用 `get()`（文件型 Provider 的 `get()` 每次都会重新扫描并解析整个
    /// 根目录）。快照由调用方在阻塞线程池上取得，见 [`Self::snapshot`]。
    ///
    /// 只登记**用户可以调用**的技能：状态不允许用户调用（`off`）的技能，以及
    /// 文件头用 `user-invocable: false` 关闭了用户调用的技能，都不登记。
    /// 否则注册表会把它们列为可调用项，而执行路径会拒绝。
    pub fn sync(
        &self,
        registry: &SlashCommandRegistryService,
        catalog: &Arc<SkillCatalogService>,
        skills: Vec<skill_command_contracts::SkillSummary>,
    ) {
        let mut skills: Vec<_> = skills
            .into_iter()
            .filter(|skill| skill.invocable_by_user())
            .map(|skill| (skill.name, skill.description))
            .collect();
        skills.sort_by(|left, right| left.0.cmp(&right.0));
        let Ok(mut registered) = self.registered.lock() else {
            return;
        };
        // 注销已消失或已不能调用的技能对应的命令。
        registered
            .retain(|registration| skills.iter().any(|(name, _)| name == registration.name()));
        // 为新出现的技能注册命令；描述已经变化的技能原地更新描述。
        for (name, description) in &skills {
            // 描述随资产变化（编辑了 frontmatter，或项目级同名技能覆盖了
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
                // 不能“先注销再重新注册”：两步之间名称是空着的，而同名的命令
                // 由另一个独立的轮询任务同步，会趁这个空档把名称注册走，之后
                // 调用同一个名称执行的就是那份命令的正文。更新失败说明这条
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
            // 内置技能的别名登记为同一个命令的别名；磁盘上的技能没有别名。
            let aliases = self
                .builtin
                .as_ref()
                .and_then(|builtin| builtin.get_builtin_skill(name))
                .map(|skill| skill.fields.aliases)
                .unwrap_or(&[]);
            match registry.register_as(
                name,
                description,
                aliases,
                skill_command_contracts::SlashCommandOrigin::Skill,
                Arc::new(SkillInvocation {
                    inline: self.inline.clone(),
                    subtasks: self.subtasks.clone(),
                    catalog: catalog.clone(),
                    name: Arc::from(name.as_str()),
                }),
            ) {
                Ok(registration) => registered.push(registration),
                Err(error) => {
                    agent_telemetry::event!(Warn, "skill slash registration skipped");
                    tracing::warn!(command = %name, error = %error, "skill slash registration skipped")
                }
            }
        }
    }
}

impl SkillSlashSync {
    /// 在阻塞线程池上读取一次目录快照。目录读不出来时返回 `None`，
    /// 调用方保留上一轮的注册不动。
    pub async fn snapshot(
        catalog: Arc<SkillCatalogService>,
    ) -> Option<Vec<skill_command_contracts::SkillSummary>> {
        // 还没有激活的条件技能不是斜杠命令。
        match tokio::task::spawn_blocking(move || catalog.list_available()).await {
            Ok(Ok(skills)) => Some(skills),
            Ok(Err(error)) => {
                agent_telemetry::event!(Warn, "skill slash sync skipped");
                tracing::warn!(error = %error, "skill slash sync skipped");
                None
            }
            Err(error) => {
                agent_telemetry::event!(Warn, "skill slash sync task failed");
                tracing::warn!(error = %error, "skill slash sync task failed");
                None
            }
        }
    }
}
