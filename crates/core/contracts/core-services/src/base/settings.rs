//! Typed settings ports for internal plugins.
use cordis_rs::Service;
use core_contracts::settings::{
    ConfigRead, ConfigSource, Registration, SettingsError, WorkspaceBinding, WorkspaceHandle,
    WriteFields, WriteResult,
};
use std::{future::Future, pin::Pin, sync::Arc};

pub type SettingsFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, SettingsError>> + Send + 'a>>;
pub trait SettingsBackend: Send + Sync + 'static {
    fn register_fields(&self, registration: Registration) -> Result<(), SettingsError>;
    fn bind_workspace(&self, binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace>;
    fn read_config<'a>(
        &'a self,
        workspace: &'a WorkspaceHandle,
        source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead>;
    fn write_fields<'a>(
        &'a self,
        workspace: &'a WorkspaceHandle,
        change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult>;
    fn write_fields_as<'a>(
        &'a self,
        owner: &'a str,
        workspace: &'a WorkspaceHandle,
        change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult>;
}

macro_rules! settings_service {
    ($service:ident,$name:literal) => {
        #[derive(Clone)]
        pub struct $service(Arc<dyn SettingsBackend>);
        impl $service {
            pub fn new(backend: Arc<dyn SettingsBackend>) -> Self {
                Self(backend)
            }
        }
        impl Service for $service {
            const NAME: &'static str = $name;
        }
    };
}
settings_service!(ConfigSchemaRegistry, "codeagent.settings.registry");
settings_service!(SettingsProvider, "codeagent.settings.provider");
settings_service!(SettingsWriter, "codeagent.settings.writer");

impl ConfigSchemaRegistry {
    pub fn register_fields(&self, registration: Registration) -> Result<(), SettingsError> {
        self.0.register_fields(registration)
    }
}
impl SettingsProvider {
    /// Keep the binding for the lifetime of the workspace; concurrent users share its cached snapshot.
    pub async fn bind_workspace(
        &self,
        binding: WorkspaceBinding,
    ) -> Result<BoundWorkspace, SettingsError> {
        self.0.bind_workspace(binding).await
    }
    pub async fn read_config(
        &self,
        workspace: &WorkspaceHandle,
        source: Option<ConfigSource>,
    ) -> Result<ConfigRead, SettingsError> {
        self.0.read_config(workspace, source).await
    }
}

/// An open settings workspace. Its last binding releases the cached view and file watches.
#[must_use = "keep this binding while using the workspace settings"]
pub struct BoundWorkspace {
    handle: WorkspaceHandle,
    release: Box<dyn Fn(&WorkspaceHandle) + Send + Sync>,
}

impl BoundWorkspace {
    pub fn new(
        handle: WorkspaceHandle,
        release: impl Fn(&WorkspaceHandle) + Send + Sync + 'static,
    ) -> Self {
        Self {
            handle,
            release: Box::new(release),
        }
    }
}

impl std::ops::Deref for BoundWorkspace {
    type Target = WorkspaceHandle;
    fn deref(&self) -> &Self::Target {
        &self.handle
    }
}

impl Drop for BoundWorkspace {
    fn drop(&mut self) {
        (self.release)(&self.handle);
    }
}
impl SettingsWriter {
    /// Hosts derive this scope from the owning plugin, never from request JSON.
    pub fn for_owner(&self, trusted_owner: &str) -> ScopedSettingsWriter {
        ScopedSettingsWriter {
            backend: Arc::clone(&self.0),
            owner: trusted_owner.to_owned(),
        }
    }
    pub async fn write_fields(
        &self,
        workspace: &WorkspaceHandle,
        change: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
        self.0.write_fields(workspace, change).await
    }
}

#[derive(Clone)]
pub struct ScopedSettingsWriter {
    backend: Arc<dyn SettingsBackend>,
    owner: String,
}
impl ScopedSettingsWriter {
    pub async fn write_fields(
        &self,
        workspace: &WorkspaceHandle,
        change: WriteFields,
    ) -> Result<WriteResult, SettingsError> {
        self.backend
            .write_fields_as(&self.owner, workspace, change)
            .await
    }
}
