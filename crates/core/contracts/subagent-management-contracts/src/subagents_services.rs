//! 子代理定义目录的 Cordis Service 槽。
//!
//! 槽里只有查询、定义文件的写入和来源注册。文件系统发现、内置定义和解析
//! 都留在 subagent-management 插件内部。

use crate::subagents::{
    AgentCatalogError, AgentDefinition, AgentFields, AgentProvider, AgentSource,
};
use cordis_rs::Service;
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
    pub fn id(&self) -> AgentProviderId {
        self.id
    }
}

impl Drop for AgentProviderRegistration {
    fn drop(&mut self) {
        self.backend.unregister_provider(self.id);
    }
}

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
    fn unregister_provider(&self, id: AgentProviderId);
}

#[derive(Clone)]
pub struct SubagentCatalogService(Arc<dyn SubagentCatalogBackend>);

impl SubagentCatalogService {
    pub fn new(backend: impl SubagentCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        self.0.list()
    }

    pub fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.get(name)
    }

    pub fn create(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.create(source, name, fields)
    }

    pub fn update(
        &self,
        source: AgentSource,
        name: &str,
        fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.update(source, name, fields)
    }

    pub fn remove(
        &self,
        source: AgentSource,
        name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        self.0.remove(source, name)
    }

    pub fn register_provider(&self, provider: Arc<dyn AgentProvider>) -> AgentProviderRegistration {
        let id = self.0.register_provider(provider);
        AgentProviderRegistration {
            backend: self.0.clone(),
            id,
        }
    }

    pub fn unregister_provider(&self, id: AgentProviderId) {
        self.0.unregister_provider(id)
    }
}

impl Service for SubagentCatalogService {
    const NAME: &'static str = "codeagent.subagent.catalog";
}
