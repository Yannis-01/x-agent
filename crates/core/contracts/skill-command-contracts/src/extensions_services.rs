//! Cordis service slots for file-backed skills and prompt commands.
//!
//! The slots expose only catalogue/lookup operations. Filesystem discovery,
//! enable/disable state and parsing stay inside the owning extension plugin.

use crate::extensions::{
    CommandDefinition, CommandProvider, CommandSummary, ExtensionError, SkillDefinition,
    SkillProvider, SkillSummary,
};
use cordis_rs::Service;
use std::sync::Arc;

/// Stable handle returned by a provider registration. The registry never
/// reuses an id, so a stale unregister cannot remove a newer provider.
pub type ExtensionProviderId = u64;

/// Dropping the handle unregisters the exact provider registration. Keeping it
/// in the owner's generation cleanup makes provider lifetime follow the plugin
/// that contributed it, without callers remembering a numeric id.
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
    /// Return the body for actual use; disabled skills are rejected.
    fn load(&self, name: &str) -> Result<String, ExtensionError>;
    fn set_enabled(&self, name: &str, enabled: bool) -> Result<SkillSummary, ExtensionError>;
    /// Contribute another skill source. The caller owns the provider's
    /// lifetime and should unregister it from its generation cleanup.
    fn register_provider(&self, provider: Arc<dyn SkillProvider>) -> ExtensionProviderId;
    fn unregister_provider(&self, id: ExtensionProviderId);
}

#[derive(Clone)]
pub struct SkillCatalogService(Arc<dyn SkillCatalogBackend>);

impl SkillCatalogService {
    pub fn new(backend: impl SkillCatalogBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn list(&self) -> Result<Vec<SkillSummary>, ExtensionError> {
        self.0.list()
    }

    pub fn get(&self, name: &str) -> Result<SkillDefinition, ExtensionError> {
        self.0.get(name)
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
    /// Return the body for actual use.
    fn load(&self, name: &str) -> Result<String, ExtensionError>;
    /// Contribute another command source. Registration order is precedence.
    fn register_provider(&self, provider: Arc<dyn CommandProvider>) -> ExtensionProviderId;
    fn unregister_provider(&self, id: ExtensionProviderId);
}

#[derive(Clone)]
pub struct CommandCatalogService(Arc<dyn CommandCatalogBackend>);

impl CommandCatalogService {
    pub fn new(backend: impl CommandCatalogBackend) -> Self {
        Self(Arc::new(backend))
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
