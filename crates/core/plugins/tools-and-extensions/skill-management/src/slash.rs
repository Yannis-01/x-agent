//! 每个技能的 `/` 调用，与目录保持同步。
//!
//! 每个发现的技能都在共享的斜杠注册表中注册为 `/<skillname>`。
//! 调用它会将技能正文作为用户 Turn 提交。基于轮询的
//! 同步器注册新技能、注销被删除的技能，使命令面
//! 无需重启即可跟随文件变化。

use skill_command_contracts::{
    SkillCatalogService, SlashCommandRegistration, SlashCommandRegistryService,
};
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult, command_input,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

struct SkillInvocation {
    catalog: Arc<SkillCatalogService>,
    name: Arc<str>,
}

impl SlashCommandHandler for SkillInvocation {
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

/// 记录当前已注册命令的技能名，使同步器在每次轮询时
/// 只处理差异部分。
#[derive(Default)]
pub struct SkillSlashSync {
    registered: Mutex<Vec<SlashCommandRegistration>>,
}

impl SkillSlashSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// 让注册表与当前目录对齐。幂等。
    ///
    /// 只读取一次目录快照：`list()` 返回的摘要已经带有描述，不再为每个名称
    /// 单独调用 `get()`（文件型 Provider 的 `get()` 每次都会重新扫描并解析整个
    /// 根目录）。快照由调用方在阻塞线程池上取得，见 [`Self::snapshot`]。
    ///
    /// 只登记**已启用**的技能：禁用的技能从注册表移除，重新启用时再登记。
    /// 否则注册表会继续把禁用的技能列为可调用项，而执行路径会拒绝它。
    pub fn sync(
        &self,
        registry: &SlashCommandRegistryService,
        catalog: &Arc<SkillCatalogService>,
        skills: Vec<skill_command_contracts::SkillSummary>,
    ) {
        let mut skills: Vec<_> = skills
            .into_iter()
            .filter(|skill| skill.enabled)
            .map(|skill| (skill.name, skill.description))
            .collect();
        skills.sort_by(|left, right| left.0.cmp(&right.0));
        let Ok(mut registered) = self.registered.lock() else {
            return;
        };
        // 注销已消失或已禁用的技能对应的命令。
        registered
            .retain(|registration| skills.iter().any(|(name, _)| name == registration.name()));
        // 为新启用的技能注册命令；描述已经变化的技能原地更新描述。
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
            match registry.register_as(
                name,
                description,
                &[],
                skill_command_contracts::SlashCommandOrigin::Skill,
                Arc::new(SkillInvocation {
                    catalog: catalog.clone(),
                    name: Arc::from(name.as_str()),
                }),
            ) {
                Ok(registration) => registered.push(registration),
                Err(error) => {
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
        match tokio::task::spawn_blocking(move || catalog.list()).await {
            Ok(Ok(skills)) => Some(skills),
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "skill slash sync skipped");
                None
            }
            Err(error) => {
                tracing::warn!(error = %error, "skill slash sync task failed");
                None
            }
        }
    }
}
