//! 文件型技能与提示词命令的 Cordis Service 槽。
//!
//! 这些槽暴露目录、查找、状态和加载操作。文件系统发现和解析都留在拥有
//! 它们的扩展插件内部。
//!
//! 带工作目录的方法以 `_at` 结尾，或者带有 `directory` 参数。项目级的资产
//! 随工作目录变化，调用方把请求对应的工作目录传进来；`None` 表示进程的
//! 当前工作目录。

use crate::extensions::{
    Caller, CommandDefinition, CommandProvider, CommandSummary, ExtensionError, ExtensionScope,
    SkillDefinition, SkillProvider, SkillState, SkillSummary, SourceScan,
};
use cordis_rs::Service;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Provider 注册后返回的稳定句柄。注册表从不复用 id，
/// 因此陈旧的注销操作不会误删更新的 Provider。
pub type ExtensionProviderId = u64;

/// 句柄 drop 时会注销对应的那条 Provider 注册。把句柄保存在
/// 所有者的代次清理中，Provider 的生命周期就会跟随贡献它的插件，
/// 调用方也无需记住数字 id。
pub struct SkillProviderRegistration {
    backend: Arc<dyn SkillCatalogBackend>,
    id: ExtensionProviderId,
}

impl SkillProviderRegistration {
    /// 登记编号。
    pub fn id(&self) -> ExtensionProviderId {
        self.id
    }
}

impl Drop for SkillProviderRegistration {
    fn drop(&mut self) {
        self.backend.unregister_provider(self.id);
    }
}

/// 登记一个命令来源后得到的凭据，用它注销这个来源。
pub struct CommandProviderRegistration {
    backend: Arc<dyn CommandCatalogBackend>,
    id: ExtensionProviderId,
}

impl CommandProviderRegistration {
    /// 登记编号。
    pub fn id(&self) -> ExtensionProviderId {
        self.id
    }
}

impl Drop for CommandProviderRegistration {
    fn drop(&mut self) {
        self.backend.unregister_provider(self.id);
    }
}

/// 插件携带的资产的名称：`插件名:资产名`。
pub fn namespaced(namespace: &str, name: &str) -> String {
    format!("{namespace}:{name}")
}

/// 与技能有关的配置项的取值，由配置模块读出后交给技能目录应用。
#[derive(Clone, Debug, PartialEq)]
pub struct SkillSettings {
    /// 每个技能的可见性状态（`skillOverrides`），优先于状态文件中保存的状态。
    pub overrides: BTreeMap<String, SkillState>,
    /// 额外的技能目录（`skills.paths`），作为扩展配置目录这一层来源。
    pub skill_paths: Vec<String>,
    /// 始终常驻上下文的技能和命令（`alwaysResidentSkills`），不参与评分。
    pub always_resident: Vec<String>,
    /// 是否启用了技能搜索工具（`skillSearchEnabled`）。启用后只有常用的技能和
    /// 命令注入上下文，其余的由模型通过 `skill_search` 查找。默认启用。
    pub search_enabled: bool,
    /// 是否允许执行技能和命令正文里的内联命令（`allowInlineShellInSkills`）。
    /// 默认不允许，见 `inline_shell` 模块。
    pub inline_shell: bool,
}

impl Default for SkillSettings {
    fn default() -> Self {
        Self {
            overrides: BTreeMap::new(),
            skill_paths: Vec::new(),
            always_resident: Vec::new(),
            search_enabled: true,
            inline_shell: false,
        }
    }
}

/// 检查调用方能否使用一个技能。状态和文件头的调用控制字段都在这里判断。
pub fn check_invocable(summary: &SkillSummary, caller: Caller) -> Result<(), ExtensionError> {
    check_skill(summary, caller)
}

/// 检查调用方能否使用一个技能。状态和文件头的调用控制字段都在这里判断。
fn check_skill(summary: &SkillSummary, caller: Caller) -> Result<(), ExtensionError> {
    let name = &summary.name;
    if summary.state == SkillState::Off {
        return Err(ExtensionError::Disabled(name.clone()));
    }
    let allowed = match caller {
        Caller::User => summary.fields.policy.user_invocable,
        // 模型调用要同时满足两个条件：状态允许（`user-only` 的技能不允许），并且
        // 文件头没有用 `disable-model-execution` 关闭模型的调用。
        Caller::Model => summary.invocable_by_model(),
    };
    if !allowed {
        return Err(ExtensionError::NotInvocable(name.clone(), caller.as_str()));
    }
    Ok(())
}

/// 检查调用方能否使用一个命令。
fn check_command(summary: &CommandSummary, caller: Caller) -> Result<(), ExtensionError> {
    let allowed = match caller {
        Caller::User => summary.invocable_by_user(),
        // `disable-model-invocation` 只把命令从清单中隐藏；显式从斜杠命令工具中
        // 隐藏的命令，以及用 `disable-model-execution` 关闭了模型调用的命令，
        // 对模型不可用。
        Caller::Model => summary.invocable_by_model(),
    };
    if !allowed {
        return Err(ExtensionError::NotInvocable(
            summary.name.clone(),
            caller.as_str(),
        ));
    }
    Ok(())
}

/// 技能目录的后端：合并各个来源、保存可见性状态，并选出常驻上下文的技能。
/// [`SkillCatalogService`] 把它发布为一个服务。
pub trait SkillCatalogBackend: Send + Sync + 'static {
    /// 列出进程当前工作目录下可见的全部技能。
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError>;
    /// 按名称取出一个技能的完整内容。
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError>;
    /// 按名称和来源作用域查找，不做同名裁决。
    ///
    /// [`Self::get`] 返回的是同名裁决后的胜出者，所以无法用它定位被覆盖的
    /// 那一个。需要精确指向某个作用域里的资产时（例如删除）必须使用这个
    /// 方法；该作用域里没有同名资产时返回 `NotFound`。
    fn get_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
    ) -> Result<SkillDefinition, ExtensionError>;
    /// 在指定的来源作用域里删除名为 `name` 的技能，返回是否真的删掉了东西。
    ///
    /// 删除交给持有该资产的来源完成，由它使用磁盘上的原生路径。与
    /// [`Self::get_in_scope`] 一样不做同名裁决：该作用域里没有同名资产时
    /// 返回 `NotFound`，不会退而删除另一个作用域里的副本。
    fn remove_in_scope(&self, name: &str, scope: ExtensionScope) -> Result<bool, ExtensionError>;
    /// 返回供实际使用的正文；禁用的技能会被拒绝。
    fn load(&self, name: &str) -> Result<String, ExtensionError>;
    /// 启用或禁用技能，等价于把状态设为 `On` 或 `Off`。
    fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError>;

    /// 列出在给定工作目录下可见的全部技能。默认实现忽略目录。
    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        let _ = directory;
        self.list()
    }
    /// 重新扫描所在作用域包含在 `scopes` 里的全部来源，返回发现的技能名称
    /// 和没能加载的候选文件。
    ///
    /// 默认实现不区分作用域，列出 `directory` 下的全部技能，也不报告候选
    /// 文件；由多个来源合并而成的目录应当覆盖它。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn rescan_at(
        &self,
        scopes: &[ExtensionScope],
        directory: Option<&Path>,
    ) -> Result<SourceScan, ExtensionError> {
        let _ = scopes;
        Ok(SourceScan {
            found: self
                .list_at(directory)?
                .into_iter()
                .map(|skill| skill.name)
                .collect(),
            skipped: Vec::new(),
        })
    }
    /// 在给定工作目录下查找技能。
    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let _ = directory;
        self.get(name)
    }
    /// 在给定工作目录下按名称和来源作用域查找。
    fn get_in_scope_at(
        &self,
        name: &str,
        scope: ExtensionScope,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let _ = directory;
        self.get_in_scope(name, scope)
    }
    /// 在给定工作目录下按作用域删除。
    fn remove_in_scope_at(
        &self,
        name: &str,
        scope: ExtensionScope,
        directory: Option<&Path>,
    ) -> Result<bool, ExtensionError> {
        let _ = directory;
        self.remove_in_scope(name, scope)
    }
    /// 为调用方加载一个技能：先检查状态和文件头的调用控制字段，再返回定义。
    /// 没有权限的调用方得到 [`ExtensionError::Disabled`] 或
    /// [`ExtensionError::NotInvocable`]。
    fn load_for(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let definition = self.get_at(name, directory)?;
        self.check_available(&definition)?;
        check_skill(&definition.summary, caller)?;
        Ok(definition)
    }
    /// 技能当前能否被加载。
    ///
    /// 默认实现总是允许。文件型技能目录用它拦住还没有激活的条件技能：带 `paths`
    /// 的技能要等用户读写了匹配的文件才可用，见 [`Self::activate_for_paths`]。
    fn check_available(&self, _definition: &SkillDefinition) -> Result<(), ExtensionError> {
        Ok(())
    }
    /// 列出当前可以使用的技能：不含还没有激活的条件技能。
    ///
    /// [`Self::list_at`] 返回全部技能，包括还没有激活的条件技能，供管理接口使用；
    /// 斜杠命令、给模型的清单和技能搜索使用这个方法。默认实现与 [`Self::list_at`]
    /// 相同。
    fn list_available_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.list_at(directory)
    }
    /// 把被操作的文件路径交给带 `paths` 的技能，激活路径匹配的技能，返回新激活的
    /// 技能名称。
    ///
    /// 激活是永久的：技能激活之后一直可以使用，直到进程结束。`directory` 是路径
    /// 的基准目录；没有给出时使用进程的工作目录。默认实现不激活任何技能。
    fn activate_for_paths(
        &self,
        _paths: &[std::path::PathBuf],
        _directory: Option<&Path>,
    ) -> Result<Vec<String>, ExtensionError> {
        Ok(Vec::new())
    }
    /// 为调用方加载一个技能，并把它文件头里的钩子登记到 `session_id` 对应的会话上。
    ///
    /// 没有给出会话时不登记钩子。默认实现不登记钩子，与 [`Self::load_for`] 相同；
    /// 文件型技能目录的实现在加载之后登记，见 `frontmatter_hooks` 模块。
    fn load_for_session(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<SkillDefinition, ExtensionError> {
        let _ = session_id;
        self.load_for(name, caller, directory)
    }
    /// 设置技能的可见性状态。默认实现只区分 `Off` 和其他状态。
    fn set_state(&self, name: &str, state: SkillState) -> Result<SkillSummary, ExtensionError> {
        let mut summary = self.set_enabled(name, state != SkillState::Off)?;
        summary.state = state;
        Ok(summary)
    }
    /// 在给定工作目录下设置技能的可见性状态。默认实现忽略目录。
    fn set_state_at(
        &self,
        name: &str,
        state: SkillState,
        directory: Option<&Path>,
    ) -> Result<SkillSummary, ExtensionError> {
        let _ = directory;
        self.set_state(name, state)
    }
    /// 接入另一个技能来源。调用方负责 Provider 的生命周期，应在自身的代次
    /// 清理中注销它。
    fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> ExtensionProviderId;
    /// 注销之前登记的技能来源。
    fn unregister_provider(&self, id: ExtensionProviderId);
    /// 从 `candidates`（模型可见的全部技能和命令的名称）中选出常驻上下文的
    /// 那些：配置中始终常驻的，加上按使用记录评分最高的至多 30 项。只在技能
    /// 搜索启用时使用。默认实现把全部候选项都视为常驻。
    fn resident_names(
        &self,
        candidates: &[String],
    ) -> Result<std::collections::BTreeSet<String>, ExtensionError> {
        Ok(candidates.iter().cloned().collect())
    }
    /// 是否启用了技能搜索工具。启用后只有常驻的技能和命令注入上下文，其余的
    /// 由模型按需搜索。
    fn skill_search_enabled(&self) -> bool {
        false
    }
    /// 应用与技能有关的配置。默认实现不做任何事情。
    fn apply_settings(&self, settings: &SkillSettings) -> Result<(), ExtensionError> {
        let _ = settings;
        Ok(())
    }
    /// 退役这份目录：之后它不再允许改写状态。
    ///
    /// 发布目录的插件在退役时要调用它。目录的句柄可能仍被调用方持有，而它的
    /// 内存里保留着一份旧的状态；如果仍然允许它写入，就会把新一代目录已经
    /// 写入状态文件的状态整份覆盖。读取不受影响。重复调用是安全的。
    fn retire(&self);
}

#[derive(Clone)]
/// 发布到服务总线上的技能目录，其他插件通过它使用技能。
pub struct SkillCatalogService(Arc<dyn SkillCatalogBackend>);

impl SkillCatalogService {
    /// 用给定的后端创建服务。
    pub fn new(backend: impl SkillCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 退役这份目录。见 [`SkillCatalogBackend::retire`]。
    pub fn retire(&self) {
        self.0.retire();
    }

    /// 这份服务背后的目录，供需要调用目录特有方法的所有者使用。
    pub fn backend(&self) -> &Arc<dyn SkillCatalogBackend> {
        &self.0
    }

    /// 列出进程当前工作目录下可见的全部技能。
    pub fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.0.list()
    }

    /// 按名称取出一个技能的完整内容。
    pub fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.0.get(name)
    }

    /// 按名称和来源作用域查找，不做同名裁决。见
    /// [`SkillCatalogBackend::get_in_scope`]。
    pub fn get_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.0.get_in_scope(name, scope)
    }

    /// 在指定的来源作用域里删除技能，返回是否真的删掉了东西。见
    /// [`SkillCatalogBackend::remove_in_scope`]。
    pub fn remove_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
    ) -> Result<bool, ExtensionError> {
        self.0.remove_in_scope(name, scope)
    }

    /// 返回供实际使用的技能正文。
    pub fn load(&self, name: &str) -> Result<String, ExtensionError> {
        self.0.load(name)
    }

    /// 为调用方加载一个技能。见 [`SkillCatalogBackend::load_for`]。
    pub fn load_for(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.0.load_for(name, caller, directory)
    }

    /// 为调用方加载一个技能，并把它文件头里的钩子登记到会话上。
    /// 见 [`SkillCatalogBackend::load_for_session`]。
    pub fn load_for_session(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.0.load_for_session(name, caller, directory, session_id)
    }

    /// 在给定工作目录下列出全部技能。
    pub fn list_at(&self, directory: Option<&Path>) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.0.list_at(directory)
    }

    /// 列出当前可以使用的技能，不含还没有激活的条件技能。
    /// 见 [`SkillCatalogBackend::list_available_at`]。
    pub fn list_available(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.0.list_available_at(None)
    }

    /// 在给定工作目录下列出当前可以使用的技能。
    pub fn list_available_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.0.list_available_at(directory)
    }

    /// 把被操作的文件路径交给带 `paths` 的技能，激活路径匹配的技能，返回新激活的
    /// 技能名称。见 [`SkillCatalogBackend::activate_for_paths`]。
    pub fn activate_for_paths(
        &self,
        paths: &[PathBuf],
        directory: Option<&Path>,
    ) -> Result<Vec<String>, ExtensionError> {
        self.0.activate_for_paths(paths, directory)
    }

    /// 重新扫描指定作用域里的来源。见 [`SkillCatalogBackend::rescan_at`]。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    pub fn rescan_at(
        &self,
        scopes: &[ExtensionScope],
        directory: Option<&Path>,
    ) -> Result<SourceScan, ExtensionError> {
        self.0.rescan_at(scopes, directory)
    }

    /// 在给定工作目录下查找技能。
    pub fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.0.get_at(name, directory)
    }

    /// 在给定工作目录下按作用域查找技能。
    pub fn get_in_scope_at(
        &self,
        name: &str,
        scope: ExtensionScope,
        directory: Option<&Path>,
    ) -> Result<SkillDefinition, ExtensionError> {
        self.0.get_in_scope_at(name, scope, directory)
    }

    /// 在给定工作目录下按作用域删除技能。
    pub fn remove_in_scope_at(
        &self,
        name: &str,
        scope: ExtensionScope,
        directory: Option<&Path>,
    ) -> Result<bool, ExtensionError> {
        self.0.remove_in_scope_at(name, scope, directory)
    }

    /// 启用或禁用一个技能，返回更新后的概要。
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError> {
        self.0.set_enabled(name, enabled)
    }

    /// 设置技能的可见性状态。
    pub fn set_state(&self, name: &str, state: SkillState) -> Result<SkillSummary, ExtensionError> {
        self.0.set_state(name, state)
    }

    /// 在给定工作目录下设置技能的可见性状态。
    pub fn set_state_at(
        &self,
        name: &str,
        state: SkillState,
        directory: Option<&Path>,
    ) -> Result<SkillSummary, ExtensionError> {
        self.0.set_state_at(name, state, directory)
    }

    /// 登记另一个技能来源，返回可用于注销它的凭据。
    pub fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> SkillProviderRegistration {
        let id = self.0.register_provider(provider);
        SkillProviderRegistration {
            backend: self.0.clone(),
            id,
        }
    }

    /// 注销之前登记的技能来源。
    pub fn unregister_provider(&self, id: ExtensionProviderId) {
        self.0.unregister_provider(id);
    }

    /// 常驻上下文的技能和命令的名称。见 [`SkillCatalogBackend::resident_names`]。
    pub fn resident_names(
        &self,
        candidates: &[String],
    ) -> Result<std::collections::BTreeSet<String>, ExtensionError> {
        self.0.resident_names(candidates)
    }

    /// 是否启用了技能搜索工具。见 [`SkillCatalogBackend::skill_search_enabled`]。
    pub fn skill_search_enabled(&self) -> bool {
        self.0.skill_search_enabled()
    }

    /// 应用与技能有关的配置。见 [`SkillCatalogBackend::apply_settings`]。
    pub fn apply_settings(&self, settings: &SkillSettings) -> Result<(), ExtensionError> {
        self.0.apply_settings(settings)
    }
}

impl Service for SkillCatalogService {
    const NAME: &'static str = "codeagent.skill.catalog";
}

/// 命令目录的后端：合并各个来源并提供命令的内容。
/// [`CommandCatalogService`] 把它发布为一个服务。
pub trait CommandCatalogBackend: Send + Sync + 'static {
    /// 列出进程当前工作目录下的全部命令。
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError>;
    /// 按名称取出一个命令的完整内容。
    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError>;
    /// 返回供实际使用的正文。
    fn load(&self, name: &str) -> Result<String, ExtensionError>;
    /// 删除名为 `name` 的命令，返回是否真的删掉了东西。
    ///
    /// 删除交给持有该资产的来源完成，由它使用磁盘上的原生路径。没有同名
    /// 资产时返回 `NotFound`。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError>;

    /// 列出在给定工作目录下可见的全部命令。默认实现忽略目录。
    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        let _ = directory;
        self.list()
    }
    /// 列出在给定工作目录下可见的全部命令的完整内容，即 [`Self::list_at`]
    /// 的每一项连同它的正文。
    ///
    /// 默认实现在 [`Self::list_at`] 的结果上逐条调用 [`Self::get_at`]，每条命令
    /// 读取两次文件；持有文件内容的来源应该改写它，只扫描一遍。
    fn definitions_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        self.list_at(directory)?
            .into_iter()
            .map(|summary| self.get_at(&summary.name, directory))
            .collect()
    }
    /// 重新扫描所在作用域包含在 `scopes` 里的全部来源，返回发现的命令名称
    /// 和没能加载的候选文件。
    ///
    /// 含义与 [`SkillCatalogBackend::rescan_at`] 相同。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn rescan_at(
        &self,
        scopes: &[ExtensionScope],
        directory: Option<&Path>,
    ) -> Result<SourceScan, ExtensionError> {
        let _ = scopes;
        Ok(SourceScan {
            found: self
                .list_at(directory)?
                .into_iter()
                .map(|command| command.name)
                .collect(),
            skipped: Vec::new(),
        })
    }
    /// 在给定工作目录下查找命令。
    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let _ = directory;
        self.get(name)
    }
    /// 在给定工作目录下删除命令；给出作用域时只在该作用域里查找。
    fn remove_at(
        &self,
        name: &str,
        scope: Option<ExtensionScope>,
        directory: Option<&Path>,
    ) -> Result<bool, ExtensionError> {
        let _ = (scope, directory);
        self.remove(name)
    }
    /// 为调用方加载一个命令：先检查文件头的调用控制字段，再返回定义。
    fn load_for(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let definition = self.get_at(name, directory)?;
        check_command(&definition.summary, caller)?;
        Ok(definition)
    }
    /// 为调用方加载一个命令，并把它文件头里的钩子登记到 `session_id` 对应的会话上。
    ///
    /// 没有给出会话时不登记钩子。默认实现不登记钩子，与 [`Self::load_for`] 相同；
    /// 文件型命令目录的实现在加载之后登记，见 `frontmatter_hooks` 模块。
    fn load_for_session(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<CommandDefinition, ExtensionError> {
        let _ = session_id;
        self.load_for(name, caller, directory)
    }
    /// 接入另一个命令来源。注册顺序即优先级。
    fn register_provider(&self, provider: Arc<dyn CommandProvider>) -> ExtensionProviderId;
    /// 注销之前登记的命令来源。
    fn unregister_provider(&self, id: ExtensionProviderId);
    /// 退役这份目录：之后它不再删除文件。
    ///
    /// 发布目录的插件在退役时要调用它。目录的句柄可能仍被调用方持有，而
    /// 新一代的目录正在使用同一个目录下的资产；旧句柄如果还能删除文件，
    /// 就会把新一代正在使用的资产删掉。读取不受影响。重复调用是安全的。
    fn retire(&self);
}

#[derive(Clone)]
/// 发布到服务总线上的命令目录，其他插件通过它使用命令。
pub struct CommandCatalogService(Arc<dyn CommandCatalogBackend>);

impl CommandCatalogService {
    /// 用给定的后端创建服务。
    pub fn new(backend: impl CommandCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 退役这份目录。见 [`CommandCatalogBackend::retire`]。
    pub fn retire(&self) {
        self.0.retire();
    }

    /// 列出进程当前工作目录下的全部命令。
    pub fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.0.list()
    }

    /// 按名称取出一个命令的完整内容。
    pub fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.0.get(name)
    }

    /// 返回供实际使用的命令正文。
    pub fn load(&self, name: &str) -> Result<String, ExtensionError> {
        self.0.load(name)
    }

    /// 删除命令，返回是否真的删掉了东西。见 [`CommandCatalogBackend::remove`]。
    pub fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        self.0.remove(name)
    }

    /// 在给定工作目录下列出全部命令。
    pub fn list_at(&self, directory: Option<&Path>) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.0.list_at(directory)
    }

    /// 在给定工作目录下列出全部命令的完整内容，每一项都带有正文。
    /// 见 [`CommandCatalogBackend::definitions_at`]。
    pub fn definitions_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<CommandDefinition>, ExtensionError> {
        self.0.definitions_at(directory)
    }

    /// 重新扫描指定作用域里的来源。见 [`CommandCatalogBackend::rescan_at`]。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    pub fn rescan_at(
        &self,
        scopes: &[ExtensionScope],
        directory: Option<&Path>,
    ) -> Result<SourceScan, ExtensionError> {
        self.0.rescan_at(scopes, directory)
    }

    /// 在给定工作目录下查找命令。
    pub fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        self.0.get_at(name, directory)
    }

    /// 在给定工作目录下删除命令；给出作用域时只在该作用域里查找。
    pub fn remove_at(
        &self,
        name: &str,
        scope: Option<ExtensionScope>,
        directory: Option<&Path>,
    ) -> Result<bool, ExtensionError> {
        self.0.remove_at(name, scope, directory)
    }

    /// 为调用方加载一个命令。见 [`CommandCatalogBackend::load_for`]。
    pub fn load_for(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
    ) -> Result<CommandDefinition, ExtensionError> {
        self.0.load_for(name, caller, directory)
    }

    /// 为调用方加载一个命令，并把它文件头里的钩子登记到会话上。
    /// 见 [`CommandCatalogBackend::load_for_session`]。
    pub fn load_for_session(
        &self,
        name: &str,
        caller: Caller,
        directory: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<CommandDefinition, ExtensionError> {
        self.0.load_for_session(name, caller, directory, session_id)
    }

    /// 登记另一个命令来源，返回可用于注销它的凭据。
    pub fn register_provider(
        &self,
        provider: Arc<dyn CommandProvider>,
    ) -> CommandProviderRegistration {
        let id = self.0.register_provider(provider);
        CommandProviderRegistration {
            backend: self.0.clone(),
            id,
        }
    }

    /// 注销之前登记的命令来源。
    pub fn unregister_provider(&self, id: ExtensionProviderId) {
        self.0.unregister_provider(id);
    }

    /// 用一个已经共享的后端创建服务。插件需要同时保留具体目录的句柄时使用，
    /// 例如技能插件在收集命令定义的钩子的修改时读写命令目录。
    pub fn from_shared(backend: Arc<dyn CommandCatalogBackend>) -> Self {
        Self(backend)
    }
}

impl Service for CommandCatalogService {
    const NAME: &'static str = "codeagent.command.catalog";
}
