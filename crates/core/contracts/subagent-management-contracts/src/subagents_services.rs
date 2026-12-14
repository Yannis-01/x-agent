//! 子代理定义目录的 Cordis Service 槽。
//!
//! 槽里只有查询、定义文件的写入和来源注册。文件系统发现、内置定义和解析
//! 都留在 subagent-management 插件内部。

use crate::subagents::{
    AgentCatalogError, AgentDefinition, AgentFields, AgentProvider, AgentScan, AgentSource,
};
use cordis_rs::Service;
use std::path::Path;
use std::sync::Arc;

/// Provider 注册后返回的稳定编号。目录从不复用编号，因此过期的注销操作
/// 不会误删之后注册的 Provider。
pub type AgentProviderId = u64;

/// 句柄 drop 时注销对应的那条 Provider 注册。把句柄保存在所有者的代次清理中，
/// Provider 的生命周期就会跟随贡献它的插件。
pub struct AgentProviderRegistration {
    backend: Arc<dyn SubagentCatalogBackend>,
    id: AgentProviderId,
}

impl AgentProviderRegistration {
    /// 这次注册的编号，可以用 [`SubagentCatalogBackend::unregister_provider`] 注销它。
    pub fn id(&self) -> AgentProviderId {
        self.id
    }
}

impl Drop for AgentProviderRegistration {
    fn drop(&mut self) {
        self.backend.unregister_provider(self.id);
    }
}

/// 定义目录的后端：合并各个来源的定义，并在指定的来源目录里写入和删除。
pub trait SubagentCatalogBackend: Send + Sync + 'static {
    /// 同名裁决后的全部定义，按名称排序。
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError>;
    /// 按名称查找同名裁决后的胜出者。
    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError>;
    /// 在 `source` 对应的目录里新建一份定义。
    ///
    /// 名称与内置定义相同，或者该目录里已经有同名定义时返回 `Conflict`。
    fn create(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError>;
    /// 修改 `source` 对应的目录里名为 `name` 的定义，只改写 `fields` 里给出的
    /// 字段。
    fn update(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError>;
    /// 删除 `source` 对应的目录里名为 `name` 的定义文件，返回被删除的定义。
    /// 该目录里没有同名定义时返回 `NotFound`。
    fn remove(&self, source: AgentSource, name: &str)
    -> Result<AgentDefinition, AgentCatalogError>;
    /// 接入另一个定义来源。调用方负责 Provider 的生命周期，应在自身的代次
    /// 清理中注销它。
    fn register_provider(&self, provider: Arc<dyn AgentProvider>) -> AgentProviderId;
    /// 注销之前用 [`Self::register_provider`] 登记的来源。编号不存在时不做任何事。
    fn unregister_provider(&self, id: AgentProviderId);

    /// 与 [`Self::list`] 相同，但项目级来源取自 `directory` 这个工作目录下的
    /// `.cac/agents`，而不是服务启动时的工作目录。`directory` 是 `None` 时与
    /// [`Self::list`] 相同。
    ///
    /// 默认实现不区分目录，直接调用 [`Self::list`]。由多个目录合并而成的目录
    /// 应当覆盖它，否则客户端在其他工作目录下看不到那个项目的定义。
    fn list_at(&self, directory: Option<&Path>) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        let _ = directory;
        self.list()
    }

    /// 与 [`Self::get`] 相同，项目级来源的取法见 [`Self::list_at`]。
    fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _ = directory;
        self.get(name)
    }

    /// 与 [`Self::create`] 相同，项目级来源的取法见 [`Self::list_at`]。
    fn create_at(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _ = directory;
        self.create(source, name, fields)
    }

    /// 与 [`Self::update`] 相同，项目级来源的取法见 [`Self::list_at`]。
    fn update_at(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _ = directory;
        self.update(source, name, fields)
    }

    /// 与 [`Self::remove`] 相同，项目级来源的取法见 [`Self::list_at`]。
    fn remove_at(
        &self,
        source: AgentSource,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        let _ = directory;
        self.remove(source, name)
    }
    /// 重新扫描来源在 `sources` 里的全部定义，返回同名裁决后的名称和没能
    /// 加载的定义文件。
    ///
    /// 默认实现不区分来源，直接列出全部定义，也不报告定义文件；由多个来源
    /// 合并而成的目录应当覆盖它。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    fn rescan(&self, sources: &[AgentSource]) -> Result<AgentScan, AgentCatalogError> {
        let _ = sources;
        Ok(AgentScan {
            found: self
                .list()?
                .into_iter()
                .map(|definition| definition.name)
                .collect(),
            skipped: Vec::new(),
        })
    }
}

#[derive(Clone)]
/// 发布到服务总线上的子代理定义目录，其他插件通过它使用子代理定义。
pub struct SubagentCatalogService(Arc<dyn SubagentCatalogBackend>);

impl SubagentCatalogService {
    /// 用给定的后端创建服务。
    pub fn new(backend: impl SubagentCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 同名裁决后的全部定义，按名称排序。
    pub fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        self.0.list()
    }

    /// 按名称查找同名裁决后的胜出者。
    ///
    /// # Errors
    ///
    /// 没有这个名称的定义，或者来源无法读取时返回错误。
    pub fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.get(name)
    }

    /// 在 `source` 对应的目录里新建一份定义。
    ///
    /// # Errors
    ///
    /// 名称不合法、这个目录里已经有同名定义，或者与内置定义同名时返回错误。
    pub fn create(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.create(source, name, fields)
    }

    /// 修改 `source` 对应的目录里名为 `name` 的定义，只改写 `fields` 里给出的
    /// 字段。
    ///
    /// # Errors
    ///
    /// 这个目录里没有这个定义，或者字段不合法时返回错误。
    pub fn update(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.update(source, name, fields)
    }

    /// 删除 `source` 对应的目录里名为 `name` 的定义文件。
    ///
    /// # Errors
    ///
    /// 这个目录里没有这个定义，或者文件无法删除时返回错误。
    pub fn remove(
        &self,
        source: AgentSource,
        name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.remove(source, name)
    }

    /// 登记另一个定义来源，返回可用于注销它的凭据。
    pub fn register_provider(&self, provider: Arc<dyn AgentProvider>) -> AgentProviderRegistration {
        let id = self.0.register_provider(provider);
        AgentProviderRegistration {
            backend: self.0.clone(),
            id,
        }
    }

    /// 注销之前登记的定义来源。
    pub fn unregister_provider(&self, id: AgentProviderId) {
        self.0.unregister_provider(id)
    }

    /// 同名裁决后的全部定义，项目级来源取自 `directory` 这个工作目录，而不是
    /// 服务启动时的工作目录。`directory` 是 `None` 时与 [`Self::list`] 相同。
    pub fn list_at(
        &self,
        directory: Option<&Path>,
    ) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        self.0.list_at(directory)
    }

    /// 按名称查找同名裁决后的胜出者，项目级来源的取法见 [`Self::list_at`]。
    ///
    /// # Errors
    ///
    /// 没有这个名称的定义，或者来源无法读取时返回错误。
    pub fn get_at(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.get_at(name, directory)
    }

    /// 在 `source` 对应的目录里新建一份定义，项目级来源的取法见
    /// [`Self::list_at`]。
    ///
    /// # Errors
    ///
    /// 名称不合法、这个目录里已经有同名定义，或者与内置定义同名时返回错误。
    pub fn create_at(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.create_at(source, name, fields, directory)
    }

    /// 修改 `source` 对应的目录里名为 `name` 的定义，项目级来源的取法见
    /// [`Self::list_at`]。
    ///
    /// # Errors
    ///
    /// 这个目录里没有这个定义，或者字段不合法时返回错误。
    pub fn update_at(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.update_at(source, name, fields, directory)
    }

    /// 删除 `source` 对应的目录里名为 `name` 的定义文件，项目级来源的取法见
    /// [`Self::list_at`]。
    ///
    /// # Errors
    ///
    /// 这个目录里没有这个定义，或者文件无法删除时返回错误。
    pub fn remove_at(
        &self,
        source: AgentSource,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.remove_at(source, name, directory)
    }

    /// 重新扫描指定来源里的定义。见 [`SubagentCatalogBackend::rescan`]。
    ///
    /// # Errors
    ///
    /// 来源无法读取时返回错误。
    pub fn rescan(&self, sources: &[AgentSource]) -> Result<AgentScan, AgentCatalogError> {
        self.0.rescan(sources)
    }
}

impl Service for SubagentCatalogService {
    const NAME: &'static str = "codeagent.subagent.catalog";
}
