//! 权限模块通过配置模块的真实服务读取配置：挂载真实的配置插件，验证规则和默认模式来自配置文件。
pub mod support;
use codeagent_plugin_authorization_and_approval::permission_evaluate::read_permission_settings::SettingsPermissionReader;
use codeagent_plugin_authorization_and_approval::{
    ApprovalConfig, PermissionApprovalPlugin, PermissionConfig, PermissionEvaluatePlugin,
};
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{ConfigRead, WorkspaceBinding};
use cordis_plugin_sdk::PreparedPlugin;
use permission_approval_contracts::permission::ManageSessionPermissionMode;
use permission_approval_contracts::permission_approval::*;
use permission_approval_contracts::services::permission_approval::PermissionApprovalService;
use serde_json::json;
use std::sync::Arc;
use support::permission_approval::{TestManager, access, request as ask_request};
use support::permission_evaluate::{evaluate_request, request, runtime, scope};

fn write_settings(name: &str, body: &str) -> (Arc<SettingsEngine>, std::path::PathBuf) {
    let root_dir = std::env::temp_dir().join(format!(
        "permission-settings-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let user_dir = root_dir.join("user");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("settings.json"), body).unwrap();
    let engine = Arc::new(SettingsEngine::new(SettingsPaths {
        home_dir: root_dir.clone(),
        user_dir,
        additional_dir: None,
    }));
    (engine, root_dir)
}

/// SDV for settings read through the real configuration plugin.
/// # Brief
/// The default mode, rules, additional directories and the bypass switch come from the user settings file
/// served by the configuration plugin.
#[tokio::test]
async fn sdv_settings_from_configuration_plugin() {
    let extra_dir = std::env::temp_dir().join(format!(
        "permission-settings-extra-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let (engine, root_dir) = write_settings(
        "main",
        &format!(
            r#"{{"permissions":{{"defaultMode":"acceptEdits","allow":["Bash(git status)"],"deny":["deny-tool"],"additionalDirectories":[{}],"disableBypassPermissionsMode":true}}}}"#,
            json!(extra_dir.to_string_lossy().replace('\\', "/"))
        ),
    );
    std::fs::create_dir_all(&extra_dir).unwrap();
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine.clone()).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();

    // 新会话没有保存过模式时，默认模式来自配置文件。
    let mode_service = root
        .get::<permission_approval_contracts::services::permission::SessionPermissionModeService>()
        .unwrap();
    let snapshot = mode_service
        .call_async(|s, _| async move { s.get_session_permission_mode(scope()).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.binding.mode_id, "acceptEdits");

    // 规则来自配置文件：allow 规则直接放行，deny 规则直接拒绝。
    let config = PermissionConfig::default();
    let git = json!({ "command": "git status", "isReadOnly": true });
    let allowed = evaluate_request(&root, config.clone(), request("Bash", git))
        .await
        .unwrap();
    assert!(matches!(
        allowed,
        permission_approval_contracts::permission::PermissionDecision::Allow { .. }
    ));
    let denied = evaluate_request(&root, config, request("deny-tool", json!({})))
        .await
        .unwrap();
    assert!(matches!(
        denied,
        permission_approval_contracts::permission::PermissionDecision::Deny { .. }
    ));

    // 额外工作目录来自配置文件：往里面的文件写入算在工作目录内，acceptEdits 模式直接放行。
    let inside_extra = json!({
        "isReadOnly": false,
        "resolvedFilePath": extra_dir.join("a.txt").to_string_lossy().replace('\\', "/"),
    });
    // 直接构造判断器时要带上配置读取入口，额外目录每次判断时从配置读取。
    let with_settings = PermissionConfig {
        settings_reader: Some(Arc::new(SettingsPermissionReader::new(
            root.get::<SettingsProvider>()
                .unwrap()
                .call_async(|s, _| {
                    let provider: &SettingsProvider = &s;
                    let provider = provider.clone();
                    async move { provider }
                })
                .await
                .unwrap(),
        ))),
        ..PermissionConfig::default()
    };
    let extra = evaluate_request(&root, with_settings, request("ask-tool", inside_extra))
        .await
        .unwrap();
    assert!(matches!(
        extra,
        permission_approval_contracts::permission::PermissionDecision::Allow { .. }
    ));

    // 禁用 bypass 来自配置文件：此时不能切换到 bypass 模式。
    let result = mode_service
        .call_async(|s, _| async move {
            s.set_session_permission_mode(scope(), Some("bypassPermissions".into()))
                .await
        })
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(permission_approval_contracts::permission::PermissionError::ModeUnavailable(_))
    ));

    // 权限模块登记过的配置项，才能在配置模块的读取结果里看到。
    let workspace = engine
        .bind_workspace(WorkspaceBinding {
            root: root_dir.clone(),
            directory: root_dir.clone(),
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();
    let ConfigRead::Workspace(view) = engine.read_config(&workspace, None).await.unwrap() else {
        panic!("expected workspace config");
    };
    assert_eq!(
        serde_json::to_value(&view.effective).unwrap()["permissions"]["allow"][0],
        json!("Bash(git status)")
    );

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
    let _ = std::fs::remove_dir_all(&extra_dir);
}

/// SDV for the approval timeout read through the real configuration plugin.
/// # Brief
/// permissionWaitTimeoutMs in the settings file becomes the default timeout of asks created by the approval plugin.
#[tokio::test]
async fn sdv_approval_timeout_from_configuration_plugin() {
    let (engine, root_dir) = write_settings("timeout", r#"{"permissionWaitTimeoutMs":60}"#);
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine).unwrap())
        .await
        .unwrap();
    // 权限插件和审批插件会登记同一批配置项，两个都挂载时登记不能互相影响。
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let approval = root
        .spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let manager = TestManager(root.get::<PermissionApprovalService>().unwrap());
    let id = manager
        .create_permission_ask(access(), ask_request("timeout"))
        .await
        .unwrap()
        .request
        .id;
    let waited = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.wait_permission_approval(access(), id.clone()),
    )
    .await
    .expect("ask should reach a final state")
    .unwrap();
    assert_eq!(waited.state, AskState::Expired);

    approval.dispose().await.unwrap();
    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}
