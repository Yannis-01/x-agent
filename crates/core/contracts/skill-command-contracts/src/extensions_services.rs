//! 文件型技能与提示词命令的 Cordis Service 槽。
//!
//! 这些槽只暴露目录/查找操作。文件系统发现、启用/禁用状态和解析
//! 都留在拥有它们的扩展插件内部。

use crate::extensions::{
    CommandDefinition, CommandProvider, CommandSummary, ExtensionError, ExtensionScope,
    SkillDefinition, SkillProvider, SkillSummary,
};
use cordis_rs::Service;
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
    pub fn id(&self) -> ExtensionProviderId {
        self.id
    }
}

impl Drop for SkillProviderRegistration {
    fn drop(&mut self) {
        self.backend.unregister_provider(self.id);
    }
}

pub struct CommandProviderRegistration {
    backend: Arc<dyn CommandCatalogBackend>,
    id: ExtensionProviderId,
}

impl CommandProviderRegistration {
    pub fn id(&self) -> ExtensionProviderId {
        self.id
    }
}

impl Drop for CommandProviderRegistration {
    fn drop(&mut self) {
        self.backend.unregister_provider(self.id);
    }
}

pub trait SkillCatalogBackend: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError>;
    fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError>;
    /// 按名称和来源作用域查找，不做同名裁决。
    ///
    /// [`Self::get`] 返回的是同名裁决后的胜出者（`Project` 覆盖 `User`），
    /// 所以无法用它定位被覆盖的那一个。需要精确指向某个作用域里的资产时
    /// （例如删除）必须使用这个方法；该作用域里没有同名资产时返回 `NotFound`。
    fn get_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
    ) -> Result<SkillDefinition, ExtensionError>;
    /// 在指定的来源作用域里删除名为 `name` 的技能，返回是否真的删掉了东西。
    ///
    /// 删除交给持有该资产的来源完成，由它使用磁盘上的原生路径。HTTP 层手里
    /// 只有展示用的 `SkillSummary::path`，其中的分隔符已被统一成正斜杠，
    /// 在 Unix 上拿它当路径用可能指向别处，出现“报告删除成功、原文件仍在”。
    /// 与 [`Self::get_in_scope`] 一样不做同名裁决：该作用域里没有同名资产时
    /// 返回 `NotFound`，不会退而删除另一个作用域里的副本。
    fn remove_in_scope(&self, name: &str, scope: ExtensionScope) -> Result<bool, ExtensionError>;
    /// 在指定的来源作用域里新建一个名为 `name` 的空技能，返回是否新建了。
    ///
    /// 与 [`Self::remove_in_scope`] 一样交给持有该作用域的来源完成，并且不做
    /// 同名裁决：只看该作用域里有没有同名技能。同名技能已存在而不允许覆盖时
    /// 返回 `false`，什么都不写。
    fn add_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
        overwrite: bool,
    ) -> Result<bool, ExtensionError>;
    /// 返回供实际使用的正文；禁用的技能会被拒绝。
    fn load(&self, name: &str) -> Result<String, ExtensionError>;
    fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError>;
    /// 接入另一个技能来源。调用方负责 Provider 的生命周期，应在自身的代次
    /// 清理中注销它。
    fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> ExtensionProviderId;
    fn unregister_provider(&self, id: ExtensionProviderId);
    /// 退役这份目录：之后它不再允许改写启停状态。
    ///
    /// 发布目录的插件在退役时要调用它。目录的句柄可能仍被调用方持有，而它的
    /// 内存里保留着一份旧的禁用集合；如果仍然允许它写入，就会把新一代目录
    /// 已经写入状态文件的状态整份覆盖。读取不受影响。重复调用是安全的。
    fn retire(&self);
}

#[derive(Clone)]
pub struct SkillCatalogService(Arc<dyn SkillCatalogBackend>);

impl SkillCatalogService {
    pub fn new(backend: impl SkillCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 退役这份目录。见 [`SkillCatalogBackend::retire`]。
    pub fn retire(&self) {
        self.0.retire();
    }

    pub fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.0.list()
    }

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

    /// 在指定的来源作用域里新建一个空技能，返回是否新建了。见
    /// [`SkillCatalogBackend::add_in_scope`]。
    pub fn add_in_scope(
        &self,
        name: &str,
        scope: ExtensionScope,
        overwrite: bool,
    ) -> Result<bool, ExtensionError> {
        self.0.add_in_scope(name, scope, overwrite)
    }

    pub fn load(&self, name: &str) -> Result<String, ExtensionError> {
        self.0.load(name)
    }

    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError> {
        self.0.set_enabled(name, enabled)
    }

    pub fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> SkillProviderRegistration {
        let id = self.0.register_provider(provider);
        SkillProviderRegistration {
            backend: self.0.clone(),
            id,
        }
    }

    pub fn unregister_provider(&self, id: ExtensionProviderId) {
        self.0.unregister_provider(id);
    }
}

impl Service for SkillCatalogService {
    const NAME: &'static str = "codeagent.skill.catalog";
}

pub trait CommandCatalogBackend: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError>;
    fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError>;
    /// 返回供实际使用的正文。
    fn load(&self, name: &str) -> Result<String, ExtensionError>;
    /// 删除名为 `name` 的命令，返回是否真的删掉了东西。
    ///
    /// 删除交给持有该资产的来源完成，由它使用磁盘上的原生路径。HTTP 层手里
    /// 只有展示用的 `CommandSummary::path`，其中的分隔符已被统一成正斜杠，
    /// 在 Unix 上拿它当路径用可能指向别处，出现“报告删除成功、原文件仍在”。
    /// 没有同名资产时返回 `NotFound`。
    fn remove(&self, name: &str) -> Result<bool, ExtensionError>;
    /// 接入另一个命令来源。注册顺序即优先级。
    fn register_provider(&self, provider: Arc<dyn CommandProvider>) -> ExtensionProviderId;
    fn unregister_provider(&self, id: ExtensionProviderId);
    /// 退役这份目录：之后它不再删除文件。
    ///
    /// 发布目录的插件在退役时要调用它。目录的句柄可能仍被调用方持有，而
    /// 新一代的目录正在使用同一个目录下的资产；旧句柄如果还能删除文件，
    /// 就会把新一代正在使用的资产删掉。读取不受影响。重复调用是安全的。
    fn retire(&self);
}

#[derive(Clone)]
pub struct CommandCatalogService(Arc<dyn CommandCatalogBackend>);

impl CommandCatalogService {
    pub fn new(backend: impl CommandCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 退役这份目录。见 [`CommandCatalogBackend::retire`]。
    pub fn retire(&self) {
        self.0.retire();
    }

    pub fn list(&self) -> Result<Vec<CommandSummary>, ExtensionError> {
        self.0.list()
    }

    pub fn get(&self, name: &str) -> Result<CommandDefinition, ExtensionError> {
        self.0.get(name)
    }

    pub fn load(&self, name: &str) -> Result<String, ExtensionError> {
        self.0.load(name)
    }

    /// 删除命令，返回是否真的删掉了东西。见 [`CommandCatalogBackend::remove`]。
    pub fn remove(&self, name: &str) -> Result<bool, ExtensionError> {
        self.0.remove(name)
    }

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

    pub fn unregister_provider(&self, id: ExtensionProviderId) {
        self.0.unregister_provider(id);
    }
}

impl Service for CommandCatalogService {
    const NAME: &'static str = "codeagent.command.catalog";
}
