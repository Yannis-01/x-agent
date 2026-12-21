#![allow(dead_code)]

use std::{collections::BTreeMap, path::Path, sync::Arc};

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, EffectiveHash, LayerStatus, Registration,
    SettingsError, SettingsValue, WorkspaceBinding, WorkspaceConfigView, WorkspaceHandle,
    WriteFields, WriteResult,
};

pub struct FakeSettingsBackend {
    views: BTreeMap<String, WorkspaceConfigView>,
}

impl FakeSettingsBackend {
    pub fn new() -> Self {
        Self {
            views: BTreeMap::new(),
        }
    }

    pub fn with_view(mut self, directory: &Path, view: WorkspaceConfigView) -> Self {
        self.views.insert(normalize_directory(directory), view);
        self
    }

    pub fn provider(self) -> SettingsProvider {
        SettingsProvider::new(Arc::new(self) as Arc<dyn SettingsBackend>)
    }
}

fn normalize_directory(directory: &Path) -> String {
    std::fs::canonicalize(directory)
        .unwrap_or_else(|_| directory.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

impl SettingsBackend for FakeSettingsBackend {
    fn register_fields(&self, _: Registration) -> Result<(), SettingsError> {
        Ok(())
    }

    fn bind_workspace(&self, binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        let directory = normalize_directory(&binding.directory);
        Box::pin(async move { Ok(BoundWorkspace::new(WorkspaceHandle::new(directory), |_| {})) })
    }

    fn read_config<'a>(
        &'a self,
        workspace: &'a WorkspaceHandle,
        _: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let view = self
            .views
            .get(workspace.as_str())
            .cloned()
            .unwrap_or_else(empty_view);
        Box::pin(async move { Ok(ConfigRead::Workspace(view)) })
    }

    fn write_fields<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _: &'a str,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }
}

pub fn layer(source: ConfigSource, status: LayerStatus) -> ConfigLayer {
    ConfigLayer {
        source,
        status,
        values: None,
        hash: None,
    }
}

pub fn empty_view() -> WorkspaceConfigView {
    WorkspaceConfigView {
        effective: BTreeMap::new(),
        effective_hash: EffectiveHash::from_bytes([0; 32]),
        layers: Vec::new(),
        diagnostics: Vec::new(),
    }
}

pub fn effective_view(effective: Document, layers: Vec<ConfigLayer>) -> WorkspaceConfigView {
    WorkspaceConfigView {
        effective,
        effective_hash: EffectiveHash::from_bytes([0; 32]),
        layers,
        diagnostics: Vec::new(),
    }
}

pub fn settings_document(
    auto_memory_enabled: bool,
    auto_memory_directory: Option<&Path>,
    additional_directories: &[&Path],
) -> Document {
    let mut document = BTreeMap::new();
    document.insert(
        "autoMemoryEnabled".into(),
        SettingsValue::Bool(auto_memory_enabled),
    );
    if let Some(directory) = auto_memory_directory {
        document.insert(
            "autoMemoryDirectory".into(),
            SettingsValue::String(directory.to_string_lossy().into_owned()),
        );
    }
    if !additional_directories.is_empty() {
        let mut permissions = BTreeMap::new();
        permissions.insert(
            "additionalDirectories".into(),
            SettingsValue::Array(
                additional_directories
                    .iter()
                    .map(|directory| {
                        SettingsValue::String(directory.to_string_lossy().into_owned())
                    })
                    .collect(),
            ),
        );
        document.insert("permissions".into(), SettingsValue::Object(permissions));
    }
    document
}
