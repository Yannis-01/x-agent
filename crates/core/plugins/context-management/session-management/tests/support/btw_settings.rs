//! 旁路提问使用计数（`btwUseCount`）的配置通道假件。
//!
//! 只实现用户层：`ScopedSettingsProvider::read_user` 走 `read_user_as`、
//! `ScopedSettingsWriter::write_user` 走 `write_user_as`。工作区读取与字段登记在本假件里
//! 不参与旁路计数，按不可用处理。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, SettingsBackend, SettingsFuture, SettingsProvider, SettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, LayerHash, LayerStatus, Registration, SettingsEdit,
    SettingsError, SettingsMutation, SettingsValue, WorkspaceBinding, WorkspaceHandle,
    WritableSource, WriteFields, WriteResult,
};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, PluginRunContext, ResourceError};

/// 用户级配置的观测键：与插件里的 `USE_COUNT_KEY` 一致。
pub const USE_COUNT_KEY: &str = "btwUseCount";

/// 用户层配置假件：一份可变文档 + 每次写入后的 `btwUseCount` 快照。
#[derive(Default)]
pub struct FakeSettings {
    values: Mutex<BTreeMap<String, SettingsValue>>,
    /// 每次 `write_user_as` 之后的 `btwUseCount` 取值（写入顺序）。
    writes: Mutex<Vec<Option<u64>>>,
    /// 当前层哈希的低字节：每次写入后加一，模拟文件被改动。
    generation: Mutex<u8>,
}

impl FakeSettings {
    /// 空的用户层配置。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预置一个用户层字段（例如已有 `btwUseCount`）。
    pub fn with_value(mut self, key: &str, value: impl Into<SettingsValue>) -> Self {
        self.values
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.to_owned(), value.into());
        self
    }

    /// 已经发生的写入次数。
    pub fn write_count(&self) -> usize {
        self.lock_writes().len()
    }

    /// 每次写入之后读到的 `btwUseCount`。
    pub fn writes(&self) -> Vec<Option<u64>> {
        self.lock_writes().clone()
    }

    /// 当前用户层里的字段值。
    pub fn value(&self, key: &str) -> Option<SettingsValue> {
        self.lock_values().get(key).cloned()
    }

    fn lock_values(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, SettingsValue>> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_writes(&self) -> std::sync::MutexGuard<'_, Vec<Option<u64>>> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn generation(&self) -> u8 {
        *self
            .generation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn hash(&self) -> LayerHash {
        LayerHash::from_bytes([self.generation(); 32_usize])
    }
}

/// 读取 `btwUseCount` 的整数值。
fn count_of(values: &BTreeMap<String, SettingsValue>) -> Option<u64> {
    values
        .get(USE_COUNT_KEY)
        .and_then(SettingsValue::as_number)
        .and_then(|number| number.as_str().parse::<u64>().ok())
}

impl SettingsBackend for FakeSettings {
    fn register_fields(&self, _registration: Registration) -> Result<(), SettingsError> {
        Ok(())
    }

    fn bind_workspace(&self, _binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async {
            Err(SettingsError::Unavailable(
                "the btw settings fake only covers the user layer".to_owned(),
            ))
        })
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Box::pin(async {
            Err(SettingsError::Unavailable(
                "the btw settings fake only covers the user layer".to_owned(),
            ))
        })
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async {
            Err(SettingsError::Unavailable(
                "the btw settings fake only covers the user layer".to_owned(),
            ))
        })
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async {
            Err(SettingsError::Unavailable(
                "the btw settings fake only covers the user layer".to_owned(),
            ))
        })
    }

    fn read_user_as<'a>(&'a self, _owner: &'a str) -> SettingsFuture<'a, ConfigLayer> {
        let values = self.lock_values().clone();
        let hash = self.hash();
        Box::pin(async move {
            Ok(ConfigLayer {
                source: ConfigSource::User,
                status: LayerStatus::Included,
                values: Some(values),
                hash: Some(hash),
            })
        })
    }

    fn write_user_as<'a>(
        &'a self,
        _owner: &'a str,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
    ) -> SettingsFuture<'a, WriteResult> {
        let current = self.hash();
        if let Some(expected) = expected_hash {
            if expected != current {
                return Box::pin(async move {
                    Err(SettingsError::LayerHashConflict {
                        source: WritableSource::User,
                        expected_hash: expected,
                        current_hash: current,
                    })
                });
            }
        }
        let changed = {
            let mut values = self.lock_values();
            let changed = apply(&mut values, mutation);
            self.lock_writes().push(count_of(&values));
            changed
        };
        *self
            .generation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) += 1_u8;
        let hash = self.hash();
        Box::pin(async move { Ok(WriteResult { changed, hash }) })
    }
}

/// 应用一次变更，返回是否改动。旁路计数只用到 `Set`/`Remove` 与单段路径。
fn apply(values: &mut BTreeMap<String, SettingsValue>, mutation: SettingsMutation) -> bool {
    match mutation {
        SettingsMutation::Edits(edits) => {
            let mut changed = false;
            for edit in edits {
                match edit {
                    SettingsEdit::Set { path, value } => {
                        values.insert(path, value);
                        changed = true;
                    }
                    SettingsEdit::Remove { path } => {
                        changed |= values.remove(&path).is_some();
                    }
                    SettingsEdit::SetPath { segments, value } => {
                        if let [key] = segments.as_slice() {
                            values.insert(key.clone(), value);
                            changed = true;
                        }
                    }
                    SettingsEdit::RemovePath { segments } => {
                        if let [key] = segments.as_slice() {
                            changed |= values.remove(key).is_some();
                        }
                    }
                }
            }
            changed
        }
        SettingsMutation::Patch(document) => {
            let changed = !document.is_empty();
            values.extend(document);
            changed
        }
    }
}

/// 把假件发布成配置模块的两个服务（读取与写入共用同一份用户层）。
pub async fn mount_fake_settings(root: &Context, settings: Arc<FakeSettings>) {
    let provider = SettingsProvider::new(Arc::clone(&settings) as Arc<dyn SettingsBackend>);
    root.plugin(
        FunctionPlugin::new(
            "test.btw-settings-provider",
            |run: PluginRunContext, service: Arc<SettingsProvider>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        provider,
    )
    .await
    .unwrap();
    let writer = SettingsWriter::new(settings as Arc<dyn SettingsBackend>);
    root.plugin(
        FunctionPlugin::new(
            "test.btw-settings-writer",
            |run: PluginRunContext, service: Arc<SettingsWriter>| async move {
                run.provide(service)?;
                Ok::<_, ResourceError>(())
            },
        ),
        writer,
    )
    .await
    .unwrap();
}
