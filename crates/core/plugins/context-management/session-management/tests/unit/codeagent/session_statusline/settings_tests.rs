//! `settings.rs` 的单元测试：`statusLine` 配置项的声明与解析，以及经配置服务读取。

use super::*;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, Document, EffectiveHash, FieldType, SettingsError, SettingsValue,
    WorkspaceBinding, WorkspaceConfigView, WorkspaceHandle, WriteFields, WriteResult,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[test]
fn registration_declares_the_status_line_object_with_three_fields() {
    let registration = registration();

    assert_eq!(registration.owner, "session-statusline");
    let [field] = registration.fields.as_slice() else {
        panic!(
            "statusLine 是本插件唯一的配置字段: {:?}",
            registration.fields
        );
    };
    assert_eq!(
        (field.path.as_str(), field.kind),
        (STATUS_LINE_KEY, FieldType::Object)
    );
    assert!(!field.open, "statusLine 不接受契约之外的子字段");
    let declared: Vec<(&str, FieldType, bool)> = field
        .properties
        .iter()
        .map(|property| (property.path.as_str(), property.kind, property.required))
        .collect();
    assert_eq!(
        declared,
        [
            ("type", FieldType::String, true),
            ("command", FieldType::String, true),
            ("padding", FieldType::Number, false),
        ]
    );
}

#[test]
fn a_command_type_with_a_command_is_configured() {
    let effective =
        json!({ "statusLine": { "type": "command", "command": "echo hi", "padding": 2 } });

    assert_eq!(
        status_line_from_effective(&effective),
        Some(StatusLineConfig {
            command: "echo hi".to_owned(),
            padding: Some(2.0_f64),
        })
    );
}

#[test]
fn padding_is_optional_and_surrounding_whitespace_of_the_command_is_trimmed() {
    let effective = json!({ "statusLine": { "type": "command", "command": "  echo hi\t" } });

    assert_eq!(
        status_line_from_effective(&effective),
        Some(StatusLineConfig {
            command: "echo hi".to_owned(),
            padding: None,
        })
    );
}

#[test]
fn anything_other_than_a_command_type_with_a_command_is_not_configured() {
    let unconfigured = [
        json!({}),
        json!({ "statusLine": "echo hi" }),
        json!({ "statusLine": { "type": "other", "command": "x" } }),
        json!({ "statusLine": { "command": "x" } }),
        json!({ "statusLine": { "type": "command", "command": "   " } }),
        json!({ "statusLine": { "type": "command", "command": 7 } }),
    ];

    for effective in &unconfigured {
        assert_eq!(status_line_from_effective(effective), None, "{effective}");
    }
}

#[test]
fn a_negative_padding_is_dropped_but_the_command_stays() {
    let effective =
        json!({ "statusLine": { "type": "command", "command": "echo hi", "padding": -1 } });

    assert_eq!(
        status_line_from_effective(&effective),
        Some(StatusLineConfig {
            command: "echo hi".to_owned(),
            padding: None,
        })
    );
}

#[test]
fn disable_all_hooks_is_read_from_the_effective_settings() {
    assert!(hooks_disabled(&json!({ "disableAllHooks": true })));
    for effective in [
        json!({}),
        json!({ "disableAllHooks": false }),
        json!({ "disableAllHooks": null }),
        json!({ "disableAllHooks": "true" }),
    ] {
        assert!(!hooks_disabled(&effective), "{effective}");
    }
}

/// 内存配置后端：返回一份可在测试中改写的生效配置，并记录绑定过的工作区。
struct FakeBackend {
    effective: Mutex<serde_json::Value>,
    bindings: Mutex<Vec<PathBuf>>,
}

impl SettingsBackend for FakeBackend {
    fn register_fields(&self, _registration: Registration) -> Result<(), SettingsError> {
        Ok(())
    }

    fn bind_workspace(&self, binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        self.bindings.lock().unwrap().push(binding.directory);
        Box::pin(async {
            Ok(BoundWorkspace::new(
                WorkspaceHandle::new("session-statusline-test"),
                |_| {},
            ))
        })
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let mut effective = Document::new();
        for (key, value) in self
            .effective
            .lock()
            .unwrap()
            .as_object()
            .into_iter()
            .flatten()
        {
            let value = serde_json::from_value::<SettingsValue>(value.clone()).unwrap();
            effective.insert(key.clone(), value);
        }
        Box::pin(async move {
            Ok(ConfigRead::Workspace(WorkspaceConfigView {
                effective,
                effective_hash: EffectiveHash::from_bytes([0_u8; 32_usize]),
                layers: Vec::new(),
                diagnostics: Vec::new(),
            }))
        })
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("单元测试只读配置".to_owned())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("单元测试只读配置".to_owned())) })
    }
}

/// 建一个返回给定生效配置的后端。
fn backend(effective: serde_json::Value) -> Arc<FakeBackend> {
    Arc::new(FakeBackend {
        effective: Mutex::new(effective),
        bindings: Mutex::default(),
    })
}

/// 用后端构造生产实现的读取器。
fn reader(backend: &Arc<FakeBackend>) -> SettingsStatusline {
    SettingsStatusline::new(SettingsProvider::new(
        Arc::clone(backend) as Arc<dyn SettingsBackend>
    ))
}

/// 当前进程目录的绝对路径。
fn directory() -> PathBuf {
    std::path::absolute(PathBuf::from(".")).unwrap()
}

#[tokio::test]
async fn the_provider_reads_the_settings_bound_to_the_session_directory() {
    let backend = backend(json!({ "statusLine": { "type": "command", "command": "echo hi" } }));
    let directory = directory();

    let config = reader(&backend).status_line(&directory).await;

    assert_eq!(
        config,
        Some(StatusLineConfig {
            command: "echo hi".to_owned(),
            padding: None,
        })
    );
    assert_eq!(
        backend.bindings.lock().unwrap().as_slice(),
        &[directory],
        "配置按会话的工作目录绑定"
    );
}

#[tokio::test]
async fn the_provider_reports_nothing_when_hooks_are_disabled() {
    let backend = backend(json!({
        "statusLine": { "type": "command", "command": "echo hi" },
        "disableAllHooks": true,
    }));

    assert_eq!(reader(&backend).status_line(&directory()).await, None);
}

#[tokio::test]
async fn the_provider_reads_again_after_a_configuration_change() {
    let backend = backend(json!({}));
    let settings = reader(&backend);
    let directory = directory();
    assert_eq!(settings.status_line(&directory).await, None);

    *backend.effective.lock().unwrap() =
        json!({ "statusLine": { "type": "command", "command": "echo hi" } });
    assert_eq!(
        settings.status_line(&directory).await,
        Some(StatusLineConfig {
            command: "echo hi".to_owned(),
            padding: None,
        }),
        "同一个目录的工作区绑定被复用，但每次调用都重新读取配置"
    );
    assert_eq!(
        backend.bindings.lock().unwrap().as_slice(),
        &[directory],
        "同一个目录只绑定一次"
    );
}
