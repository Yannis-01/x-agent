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
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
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
        _raw_args: &'a str,
        _context: &'a SlashCommandContext<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<SlashCommandResult, SlashCommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            let body = self.catalog.load(&self.name).map_err(|error| {
                SlashCommandError::Failed(self.name.to_string(), error.to_string())
            })?;
            Ok(SlashCommandResult::Submit(body))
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
    pub fn sync(&self, registry: &SlashCommandRegistryService, catalog: &Arc<SkillCatalogService>) {
        let mut names: Vec<String> = match catalog.list() {
            Ok(skills) => skills.into_iter().map(|skill| skill.name).collect(),
            Err(error) => {
                tracing::warn!(error = %error, "skill slash sync skipped");
                return;
            }
        };
        names.sort();
        let Ok(mut registered) = self.registered.lock() else {
            return;
        };
        // 注销技能已消失的命令。
        registered.retain(|registration| names.iter().any(|name| name == registration.name()));
        // 为新发现的技能注册命令；描述已经变化的技能先注销再重新注册。
        for name in &names {
            // 描述随资产变化（编辑了 frontmatter，或项目级同名技能覆盖了
            // 用户级的）。只按名称去重会让注册表一直保留第一次注册时的
            // 描述，而执行时 handler 会重新加载正文，造成列表与实际执行不一致。
            let description = catalog
                .get(name)
                .map(|skill| skill.summary.description)
                .unwrap_or_default();
            let existing = registered
                .iter()
                .position(|registration| registration.name() == name);
            match existing {
                // 名称和描述都没变：保持现有注册。
                Some(index) if registered[index].description() == description => continue,
                // 描述变了：先注销旧注册，下面用新描述重新注册。
                Some(index) => {
                    registered.swap_remove(index);
                }
                None => {}
            }
            match registry.register(
                name,
                &description,
                &[],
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
