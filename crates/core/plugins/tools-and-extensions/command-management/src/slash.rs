//! 每个命令资产的 `/` 调用，与目录保持同步。
//!
//! 每个发现的 `.md` 命令都注册为 `/<name>`（子目录构成 `:`
//! 命名空间，因此 `team/fix.md` 对应 `/team:fix`）。调用它会将提示词
//! 正文作为用户 Turn 提交。基于轮询的同步器注册新命令、
//! 注销被删除的命令，使命令面跟随文件变化。

use skill_command_contracts::{
    CommandCatalogService, SlashCommandRegistration, SlashCommandRegistryService,
};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult, command_input,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct CommandInvocation {
    catalog: Arc<CommandCatalogService>,
    name: Arc<str>,
}

impl SlashCommandHandler for CommandInvocation {
    fn execute<'a>(
        &'a self,
        raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            let body = self.catalog.load(&self.name).map_err(|error| {
                SlashCommandError::Failed(self.name.to_string(), error.to_string())
            })?;
            // 用户在 `/名称` 之后输入的内容是这次调用的参数，要随正文一起提交。
            Ok(SlashCommandResult::Submit(command_input(&body, raw_args)))
        })
    }
}

/// 记录当前已注册 `/` 命令的命令名，使同步器在每次轮询时
/// 只处理差异部分。
#[derive(Default)]
pub struct CommandSlashSync {
    registered: Mutex<Vec<SlashCommandRegistration>>,
}

impl CommandSlashSync {
    pub fn new() -> Self {
        Self::default()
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
        let mut commands: Vec<_> = commands
            .into_iter()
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
                    catalog: catalog.clone(),
                    name: Arc::from(name.as_str()),
                }),
            ) {
                Ok(registration) => registered.push(registration),
                Err(error) => {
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
                tracing::warn!(error = %error, "command slash sync skipped");
                None
            }
            Err(error) => {
                tracing::warn!(error = %error, "command slash sync task failed");
                None
            }
        }
    }
}
