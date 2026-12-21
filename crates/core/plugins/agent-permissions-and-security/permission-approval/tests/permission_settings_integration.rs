//! 权限模块通过配置模块的真实服务读取配置：挂载真实的配置插件，验证规则和默认模式来自配置文件。
pub mod support;
use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_permission::contracts::permission::{
    AddAdditionalDirectory, AdditionalDirectory, AdditionalDirectorySource, DecisionVote,
    ManageAdditionalDirectories, ManageSessionPermissionMode, ModeSelection, PermissionDecision,
    PermissionError, RemoveAdditionalDirectory,
};
use codeagent_plugin_permission::contracts::permission_rules::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, ListPermissionRulesQuery, PermissionRuleItem, PermissionRuleSource,
    PermissionRuleValue, RuleBehavior,
};
use codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService;
use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
use codeagent_plugin_permission::permission_evaluate::read_permission_settings::SettingsPermissionReader;
use codeagent_plugin_permission::permission_rules::parse_permission_rules::parse_permission_rule;
use codeagent_plugin_permission::{PermissionConfig, PermissionEvaluatePlugin};
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::WritableSource;
use configuration_and_feature_flags_contracts::settings::{ConfigRead, WorkspaceBinding};
use cordis_plugin_sdk::{Context, PreparedPlugin, ServiceRef};
use serde_json::json;
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};
use support::permission_approval::{TestManager, request as ask_request};
use support::permission_evaluate::{evaluate_request, request, runtime, session};
use support::settings::{set_field, write_user_settings};

fn write_settings(name: &str, body: &str) -> (SettingsPaths, std::path::PathBuf) {
    let root_dir = std::env::temp_dir().join(format!(
        "permission-settings-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    (write_user_settings(&root_dir, body), root_dir)
}

/// 不会被取消的效果信号。
struct NoCancellation;
impl codeagent_plugin_permission_approval::contracts::permission_approval::EffectCancellation
    for NoCancellation
{
    fn is_cancelled(&self) -> bool {
        false
    }
    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::pending())
    }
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
    let (paths, root_dir) = write_settings(
        "main",
        &format!(
            r#"{{"permissions":{{"defaultMode":"acceptEdits","allow":["Bash(git status)"],"deny":["deny-tool"],"additionalDirectories":[{}],"disableBypassPermissionsMode":true}}}}"#,
            json!(extra_dir.to_string_lossy().replace('\\', "/"))
        ),
    );
    std::fs::create_dir_all(&extra_dir).unwrap();
    let runtime = runtime();
    let root = runtime.context();
    let environment = support::permission_evaluate::mount_environment(&root).await;
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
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
        .get::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
        .unwrap();
    let snapshot = mode_service
        .call_async(|s, _| async move { s.get_session_permission_mode(session()).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.binding.mode_id, "acceptEdits");

    // 规则来自配置文件：allow 规则直接放行，deny 规则直接拒绝。
    let config = PermissionConfig::default();
    // Bash 在工具运行时里声明为可写；没有路径的只读调用会在模式判断之前放行，不能用它构造询问。
    let git = json!({ "command": "git status", "isReadOnly": false });
    let allowed = evaluate_request(&root, config.clone(), request("Bash", git))
        .await
        .unwrap();
    assert!(matches!(
        allowed,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Allow { .. }
    ));
    let denied = evaluate_request(&root, config, request("deny-tool", json!({})))
        .await
        .unwrap();
    assert!(matches!(
        denied,
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Deny { .. }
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
        codeagent_plugin_permission::contracts::permission::PermissionDecision::Allow { .. }
    ));

    // 禁用 bypass 来自配置文件：此时不能切换到 bypass 模式。
    let result = mode_service
        .call_async(|s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(session(), "bypassPermissions"))
                .await
        })
        .await
        .unwrap();
    assert!(matches!(
        result,
        Err(
            codeagent_plugin_permission::contracts::permission::PermissionError::ModeUnavailable(_)
        )
    ));

    // 权限模块登记过的配置项，才能在配置模块的读取结果里看到。
    let reader = root
        .get::<SettingsProvider>()
        .unwrap()
        .call(|s, _| s.clone())
        .unwrap();
    let workspace = reader
        .bind_workspace(WorkspaceBinding {
            root: root_dir.clone(),
            directory: root_dir.clone(),
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .unwrap();
    let ConfigRead::Workspace(view) = reader.read_config(&workspace, None).await.unwrap() else {
        panic!("expected workspace config");
    };
    assert_eq!(
        serde_json::to_value(&view.effective).unwrap()["permissions"]["allow"][0],
        json!("Bash(git status)")
    );

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    environment.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
    let _ = std::fs::remove_dir_all(&extra_dir);
}

/// 通过权限插件登记一个额外工作目录，返回更新后的目录列表。
async fn add_directory(
    service: &ServiceRef<AdditionalDirectoriesService>,
    session_id: &'static str,
    path: PathBuf,
    persist: bool,
) -> Result<Vec<AdditionalDirectory>, PermissionError> {
    service
        .call_async(move |manager, _| async move {
            manager
                .add_additional_directory(AddAdditionalDirectory {
                    session_id: session_id.to_owned(),
                    path,
                    persist,
                    directory: None,
                })
                .await
        })
        .await
        .unwrap()
}

/// 通过权限插件删除一个额外工作目录，返回更新后的目录列表。
async fn remove_directory(
    service: &ServiceRef<AdditionalDirectoriesService>,
    path: PathBuf,
    persist: bool,
) -> Result<Vec<AdditionalDirectory>, PermissionError> {
    service
        .call_async(move |manager, _| async move {
            manager
                .remove_additional_directory(RemoveAdditionalDirectory {
                    session_id: "s".to_owned(),
                    path,
                    persist,
                    directory: None,
                })
                .await
        })
        .await
        .unwrap()
}

/// SDV for persisting an additional working directory.
/// # Brief
/// A directory added with persist=true is written to the user settings file and listed with the
/// userSettings source for every session. Removing it without persisting only hides it from that
/// session; removing it with persisting deletes it from the file. A directory added without
/// persisting belongs to the session only, and a relative path is rejected.
#[tokio::test]
async fn sdv_persisted_additional_directory_is_written_to_user_settings() {
    let (paths, root_dir) = write_settings(
        "directories",
        r#"{"permissions":{"allow":["Bash(git status)"]}}"#,
    );
    let extra = tempfile::tempdir().unwrap();
    let extra = extra.path().to_path_buf();
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let service = root.get::<AdditionalDirectoriesService>().unwrap();
    let count = |session_id: &'static str| {
        let service = service.clone();
        async move {
            service
                .call_async(move |manager, _| async move {
                    manager.list_additional_directories(session_id, None).await
                })
                .await
                .unwrap()
                .unwrap()
                .len()
        }
    };
    let saved = || {
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(root_dir.join("user").join("settings.json")).unwrap(),
        )
        .unwrap()
    };

    // 持久化添加：写入用户级配置文件，对每个会话都生效。
    let listed = add_directory(&service, "s", extra.clone(), true)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, extra);
    assert_eq!(listed[0].source, AdditionalDirectorySource::UserSettings);
    assert_eq!(
        saved()["permissions"]["additionalDirectories"],
        json!([extra.to_string_lossy()])
    );
    // 用户级配置文件里原有的其他内容保持不变。
    assert_eq!(saved()["permissions"]["allow"], json!(["Bash(git status)"]));
    assert_eq!(count("another").await, 1);

    // 不持久化添加：只对该会话生效，配置文件不变。
    let temporary = tempfile::tempdir().unwrap();
    let temporary = temporary.keep();
    assert_eq!(
        add_directory(&service, "s", temporary.clone(), false)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(count("another").await, 1);
    assert_eq!(
        saved()["permissions"]["additionalDirectories"],
        json!([extra.to_string_lossy()])
    );

    // 相对路径不能作为额外工作目录。
    let error = add_directory(&service, "s", PathBuf::from("relative"), true)
        .await
        .unwrap_err();
    assert!(matches!(error, PermissionError::InvalidRequest(_)));

    // 不持久化删除：会话级目录从内存里移除，配置文件不变。
    assert_eq!(
        remove_directory(&service, temporary, false)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        saved()["permissions"]["additionalDirectories"],
        json!([extra.to_string_lossy()])
    );

    // 不持久化删除一个配置里的目录：只对该会话移除，配置文件和其他会话不受影响。
    assert_eq!(
        remove_directory(&service, extra.clone(), false)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(count("another").await, 1);
    assert_eq!(
        saved()["permissions"]["additionalDirectories"],
        json!([extra.to_string_lossy()])
    );

    // 持久化删除：用户级配置里的目录从配置文件里移除，对每个会话都不再生效。
    assert_eq!(
        remove_directory(&service, extra.clone(), true)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(saved()["permissions"]["additionalDirectories"], json!([]));
    assert_eq!(count("another").await, 0);
    assert!(matches!(
        remove_directory(&service, extra, true).await.unwrap_err(),
        PermissionError::DirectoryNotFound(_)
    ));

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

/// SDV for the approval timeout read through the real configuration plugin.
/// # Brief
/// permissionWaitTimeoutMs in the settings file becomes the default timeout of asks created by the approval plugin.
#[tokio::test]
async fn sdv_approval_timeout_from_configuration_plugin() {
    let (paths, root_dir) = write_settings("timeout", r#"{"permissionWaitTimeoutMs":60}"#);
    let runtime = runtime();
    let root = runtime.context();
    support::session::mount(&root).await;
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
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
        .create_permission_ask(ask_request("timeout"))
        .await
        .unwrap()
        .request
        .id;
    let waited = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.wait_permission_approval(id.clone()),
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

/// 取得规则增删查服务。
fn rule_editor(root: &Context) -> ServiceRef<EditPermissionRulesService> {
    root.get::<EditPermissionRulesService>().unwrap()
}

/// 生成一条新增规则的请求。
fn add_request(
    source: PermissionRuleSource,
    tool: &str,
    content: Option<&str>,
) -> AddPermissionRuleRequest {
    AddPermissionRuleRequest {
        source,
        behavior: RuleBehavior::Allow,
        rule_value: PermissionRuleValue {
            tool_name: tool.into(),
            rule_content: content.map(str::to_owned),
        },
        directory: None,
        workspace: None,
        session_id: None,
    }
}

/// 生成一条删除规则的请求。
fn delete_request(source: PermissionRuleSource, raw: &str) -> DeletePermissionRuleRequest {
    DeletePermissionRuleRequest {
        source,
        behavior: RuleBehavior::Allow,
        raw_rule_string: raw.into(),
        directory: None,
        workspace: None,
        session_id: None,
    }
}

/// 通过规则接口追加一条规则。
async fn add_rule(
    root: &Context,
    request: AddPermissionRuleRequest,
) -> Result<AddPermissionRuleReceipt, PermissionError> {
    rule_editor(root)
        .call_async(move |s, _| async move { s.add_permission_rule(request).await })
        .await
        .map_err(|_| PermissionError::StoreFailure("rule editing service is unavailable".into()))?
}

/// 通过规则接口删除一条规则。
async fn delete_rule(
    root: &Context,
    request: DeletePermissionRuleRequest,
) -> Result<bool, PermissionError> {
    rule_editor(root)
        .call_async(move |s, _| async move { s.delete_permission_rule(request).await })
        .await
        .map_err(|_| PermissionError::StoreFailure("rule editing service is unavailable".into()))?
}

/// 通过规则接口查询规则。
async fn list_rules(
    root: &Context,
    query: ListPermissionRulesQuery,
) -> Result<Vec<PermissionRuleItem>, PermissionError> {
    rule_editor(root)
        .call_async(move |s, _| async move { s.list_permission_rules(query).await })
        .await
        .map_err(|_| PermissionError::StoreFailure("rule editing service is unavailable".into()))?
}

/// SDV for listing, adding and deleting rules in settings.
/// # Brief
/// add writes the rule into the user settings file, returns the rule item and takes effect at once;
/// list returns rule items with source, behavior, value, raw string and the editable flag, and can
/// filter by behavior; delete removes the rule and reports the rule as missing on a second attempt;
/// read-only sources and malformed rules are rejected.
#[tokio::test]
async fn sdv_rule_add_delete_load_through_configuration_plugin() {
    let (paths, root_dir) = write_settings("rules", r#"{"permissions":{"deny":["deny-tool"]}}"#);
    let runtime = runtime();
    let root = runtime.context();
    support::session::mount(&root).await;
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();

    // 新增接口返回的规则项与规格一致，规则写入后立即生效。
    let added = add_rule(
        &root,
        add_request(
            PermissionRuleSource::UserSettings,
            "Bash",
            Some("git status"),
        ),
    )
    .await
    .unwrap();
    assert!(added.success);
    assert_eq!(added.rule.source, "userSettings");
    assert_eq!(added.rule.rule_behavior, RuleBehavior::Allow);
    assert_eq!(added.rule.rule_value.tool_name, "Bash");
    assert_eq!(
        added.rule.rule_value.rule_content.as_deref(),
        Some("git status")
    );
    assert_eq!(added.rule.raw_rule_string, "Bash(git status)");
    assert!(added.rule.editable);
    let git = json!({ "command": "git status", "isReadOnly": false });
    let allowed = evaluate_request(&root, PermissionConfig::default(), request("Bash", git))
        .await
        .unwrap();
    assert!(matches!(allowed, PermissionDecision::Allow { .. }));

    // 规则确实写进了配置文件。
    let written = std::fs::read_to_string(root_dir.join("user/settings.json")).unwrap();
    assert!(written.contains("Bash(git status)"), "{written}");

    // 查询接口返回各来源的规则，并可以按行为过滤。
    let all = list_rules(&root, ListPermissionRulesQuery::default())
        .await
        .unwrap();
    let denied: Vec<_> = all
        .iter()
        .filter(|rule| rule.rule_behavior == RuleBehavior::Deny)
        .collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].raw_rule_string, "deny-tool");
    assert_eq!(denied[0].rule_value.tool_name, "deny-tool");
    let allowed_only = list_rules(
        &root,
        ListPermissionRulesQuery {
            behavior: Some(RuleBehavior::Allow),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        allowed_only
            .iter()
            .all(|rule| rule.rule_behavior == RuleBehavior::Allow)
    );
    assert!(
        allowed_only
            .iter()
            .any(|rule| rule.raw_rule_string == "Bash(git status)")
    );

    // 删除接口返回 true；删除后规则不再生效，再删一次报告规则不存在（对应 404）。
    assert!(
        delete_rule(
            &root,
            delete_request(PermissionRuleSource::UserSettings, "Bash(git status)")
        )
        .await
        .unwrap()
    );
    let missing = delete_rule(
        &root,
        delete_request(PermissionRuleSource::UserSettings, "Bash(git status)"),
    )
    .await
    .unwrap_err();
    assert!(matches!(missing, PermissionError::RuleNotFound(_)));
    assert_eq!(missing.http_status(), 404);
    let git = json!({ "command": "git status", "isReadOnly": false });
    let after = evaluate_request(&root, PermissionConfig::default(), request("Bash", git))
        .await
        .unwrap();
    assert!(matches!(after, PermissionDecision::Ask(_)));

    // 只读来源返回参数错误（400），格式错误的规则不会被写入。
    let read_only = add_rule(
        &root,
        add_request(PermissionRuleSource::Builtin, "Bash", None),
    )
    .await
    .unwrap_err();
    assert_eq!(read_only.http_status(), 400);
    let malformed = add_rule(
        &root,
        add_request(PermissionRuleSource::UserSettings, "", None),
    )
    .await
    .unwrap_err();
    assert_eq!(malformed.http_status(), 400);
    let unsupported = add_rule(
        &root,
        add_request(
            PermissionRuleSource::UserSettings,
            "Bash",
            Some("git status"),
        ),
    )
    .await;
    assert!(unsupported.is_ok());

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

/// SDV for reloading rules when settings change outside of the rule API.
/// # Brief
/// A rule written through the configuration plugin's own writer takes effect without restarting.
#[tokio::test]
async fn sdv_config_change_reloads_rules() {
    let (paths, root_dir) = write_settings("reload", r#"{"permissions":{}}"#);
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let config = PermissionConfig::default();
    let before = evaluate_request(&root, config.clone(), request("some-tool", json!({})))
        .await
        .unwrap();
    assert!(matches!(before, PermissionDecision::Ask(_)));

    // 绕过规则接口，直接通过配置模块写入一条拒绝规则。
    set_field(
        &root,
        &root_dir,
        WritableSource::User,
        "permissions.deny",
        json!(["some-tool"]),
    )
    .await;

    // 配置变更通知是异步到达的，最多等待一小段时间。
    let mut denied = false;
    for _ in 0..50 {
        let decision = evaluate_request(&root, config.clone(), request("some-tool", json!({})))
            .await
            .unwrap();
        if matches!(decision, PermissionDecision::Deny { .. }) {
            denied = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(denied, "rule written to settings should be reloaded");

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

#[tokio::test]
async fn settings_restart_preserves_the_catalog_with_the_permission_plugin_mounted() {
    use configuration_and_feature_flags_contracts::{
        services::ConfigSchemaRegistry,
        settings::{FieldSpec, Registration},
    };
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let paths = write_user_settings(temp.path(), "{}");
    let schema_file = paths.user_dir.join("settings.schema.json");
    let rt = runtime();
    let root = rt.context();
    let settings = root.plugin(SettingsPlugin, Some(paths)).await.unwrap();
    let permission = root
        .plugin(PermissionEvaluatePlugin, PermissionConfig::default())
        .await
        .unwrap();
    permission.ready().await.unwrap();

    // 权限插件可以再次 apply。额外登记一个只写一次的字段，可验证注册表本身得到保留。
    root.get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new(
                "restart-test",
                [FieldSpec::boolean("registeredOnce")],
            ))
        })
        .unwrap()
        .unwrap();
    let read_schema = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&schema_file).unwrap()).unwrap()
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while read_schema()["properties"].get("registeredOnce").is_none() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the initial schema should include the last registration");
    std::fs::remove_file(&schema_file).unwrap();
    let before = settings.state().generation_id;
    assert_ne!(settings.restart().await.unwrap().generation_id, before);
    let schema = read_schema();
    for (field, kind) in [
        ("permissions", "object"),
        ("permissionExplainerEnabled", "boolean"),
        ("permissionWaitTimeoutMs", "integer"),
        ("registeredOnce", "boolean"),
    ] {
        assert_eq!(
            schema["properties"][field]["type"],
            json!([kind, "null"]),
            "{field}"
        );
    }
    permission.retire().await.unwrap();
    settings.retire().await.unwrap();
}

#[tokio::test]
async fn external_settings_edit_reloads_live_permission_rules_after_settings_restart() {
    use codeagent_plugin_permission::contracts::{
        permission_rules::RuleManagement, services::permission_rules::RuleManagementService,
    };
    use codeagent_plugin_permission::permission_rules::workspace_rule_scope;
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let paths = write_user_settings(
        temp.path(),
        r#"{"permissions":{"allow":["Read(one.txt)"]}}"#,
    );
    let file = paths.user_dir.join("settings.json");
    let rt = runtime();
    let root = rt.context();
    let settings = root.plugin(SettingsPlugin, Some(paths)).await.unwrap();
    let permission = root
        .plugin(
            PermissionEvaluatePlugin,
            PermissionConfig {
                default_working_directory: Some(temp.path().into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    permission.ready().await.unwrap();
    settings.restart().await.unwrap();
    let generation = permission.settle().await.unwrap().generation_id;
    // 只查权限插件的内存规则，不触发 Settings 读盘或主动刷新。
    let rules = root.get::<RuleManagementService>().unwrap();
    let scope = workspace_rule_scope(temp.path().to_str().unwrap());
    let snapshot = || {
        let scope = scope.clone();
        rules.call_async(move |service, _| async move { service.get_permission_rules(scope).await })
    };
    let allow = parse_permission_rule(
        "Read(one.txt)",
        DecisionVote::Allow,
        PermissionRuleSource::UserSettings,
    )
    .unwrap();
    let deny = parse_permission_rule(
        "Read(one.txt)",
        DecisionVote::Deny,
        PermissionRuleSource::UserSettings,
    )
    .unwrap();
    let before = snapshot().await.unwrap().unwrap().rules;
    assert!(before.contains(&allow) && !before.contains(&deny));
    std::fs::write(file, r#"{"permissions":{"deny":["Read(one.txt)"]}}"#).unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let current = snapshot().await.unwrap().unwrap().rules;
            if current.contains(&deny) && !current.contains(&allow) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the external edit should replace the live permission rule");
    assert_eq!(permission.state().generation_id, generation);
    permission.retire().await.unwrap();
    settings.retire().await.unwrap();
}

/// SDV for the "always allow" rule written back to settings.
/// # Brief
/// The settings rule effect appends the allowed rule to the user settings file through the rule
/// editor, writes it only once, and the rule takes effect in memory at once.
#[tokio::test]
async fn sdv_always_allow_writes_rule_to_settings() {
    let (paths, root_dir) = write_settings("always", r#"{"permissions":{}}"#);
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    // “始终允许”的效果通过规则编辑服务写入配置文件，并立即刷新内存里的规则。
    let effect = codeagent_plugin_permission_approval::permission_approval_effects::SettingsRuleGrantEffect::new(Some(root.clone()));
    let plan = codeagent_plugin_permission_approval::contracts::permission_approval::AlwaysAuthorizationPlan {
        handler_id: "settings_rule_grant".into(),
        plan_schema: "settings-rule-grant/v1".into(),
        parameters: json!({
            "source": "userSettings",
            "rules": [parse_permission_rule(
                "Bash(git status)",
                DecisionVote::Allow,
                PermissionRuleSource::UserSettings,
            )
            .unwrap()]
        }),
        authorization_summary: "Always allow git status".into(),
    };
    let apply = || {
        let effect = &effect;
        let plan = &plan;
        async move {
            codeagent_plugin_permission_approval::contracts::permission_approval::ApprovalEffectHandler::apply(
                effect,
                "effect".into(),
                plan,
                Arc::new(NoCancellation),
            )
            .await
            .unwrap()
        }
    };
    assert!(matches!(apply().await, EffectApplyOutcome::Applied(_)));
    // 重复写入同一条规则不会在配置里出现两次。
    assert!(matches!(apply().await, EffectApplyOutcome::Applied(_)));
    // 写入后内存里的规则立即生效，不需要等待配置变更通知。
    let git_now = json!({ "command": "git status", "isReadOnly": true });
    let allowed_now =
        evaluate_request(&root, PermissionConfig::default(), request("Bash", git_now))
            .await
            .unwrap();
    assert!(matches!(allowed_now, PermissionDecision::Allow { .. }));
    let saved = list_rules(&root, ListPermissionRulesQuery::default())
        .await
        .unwrap();
    let written: Vec<_> = saved
        .iter()
        .filter(|rule| rule.source == "userSettings")
        .map(|rule| rule.raw_rule_string.as_str())
        .collect();
    assert_eq!(written, ["Bash(git status)"]);
    let git = json!({ "command": "git status", "isReadOnly": false });
    let allowed = evaluate_request(&root, PermissionConfig::default(), request("Bash", git))
        .await
        .unwrap();
    assert!(matches!(allowed, PermissionDecision::Allow { .. }));

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

/// SDV for the approval timeout after a configuration change.
/// # Brief
/// permissionWaitTimeoutMs is read when the approval plugin starts and again when the configuration
/// changes; a request created after the change uses the new timeout, and one created before it keeps its own.
#[tokio::test]
async fn sdv_approval_timeout_follows_configuration_changes() {
    let (paths, root_dir) =
        write_settings("timeout-change", r#"{"permissionWaitTimeoutMs":600000}"#);
    let runtime = runtime();
    let root = runtime.context();
    support::session::mount(&root).await;
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let approval = root
        .spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let manager = TestManager(root.get::<PermissionApprovalService>().unwrap());
    // 启动时的超时很长：请求创建后保持等待。
    let before = manager
        .create_permission_ask(ask_request("before-change"))
        .await
        .unwrap()
        .request
        .id;
    assert_eq!(
        manager
            .get_permission_ask(before.clone())
            .await
            .unwrap()
            .state,
        AskState::Pending
    );

    // 通过配置模块把超时改短。
    set_field(
        &root,
        &root_dir,
        WritableSource::User,
        "permissionWaitTimeoutMs",
        json!(60_i64),
    )
    .await;

    // 变更通知异步到达：之后新建的请求按新的超时过期。
    let mut expired_after_change = false;
    for attempt in 0..20 {
        let id = manager
            .create_permission_ask(ask_request(&format!("after-change-{attempt}")))
            .await
            .unwrap()
            .request
            .id;
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(400),
            manager.wait_permission_approval(id),
        )
        .await;
        if let Ok(waited) = waited
            && waited.unwrap().state == AskState::Expired
        {
            expired_after_change = true;
            break;
        }
    }
    assert!(
        expired_after_change,
        "the new timeout should apply to new requests"
    );
    // 变更前创建的请求保留原来的超时，仍然在等待。
    assert_eq!(
        manager.get_permission_ask(before).await.unwrap().state,
        AskState::Pending
    );
    approval.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

/// SDV for rule requests that only name a workspace.
/// # Brief
/// A rule request with workspace but no directory is rejected instead of falling back to another
/// directory; the same request with a directory is accepted.
#[tokio::test]
async fn sdv_rule_request_with_workspace_only_is_rejected() {
    let (paths, root_dir) = write_settings("workspace-only", r#"{"permissions":{}}"#);
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let rejected = rule_editor(&root)
        .call_async(|s, _| async move {
            s.list_permission_rules(ListPermissionRulesQuery {
                behavior: None,
                directory: None,
                workspace: Some("some-workspace".into()),
                session_id: None,
            })
            .await
        })
        .await
        .unwrap();
    assert!(
        matches!(rejected, Err(PermissionError::InvalidRequest(_))),
        "{rejected:?}"
    );
    let accepted = list_rules(
        &root,
        ListPermissionRulesQuery {
            behavior: None,
            directory: Some(root_dir.to_string_lossy().to_string()),
            workspace: None,
            session_id: None,
        },
    )
    .await;
    assert!(accepted.is_ok(), "{accepted:?}");
    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

/// SDV for the default mode names accepted in the settings file.
/// # Brief
/// `bypass`, the name TUI clients write, selects bypassPermissions for new sessions so an operation without an allow rule is allowed without asking; `bypassPermissions` keeps working; an unknown name still falls back to default, which asks.
#[tokio::test]
async fn sdv_default_mode_accepts_the_short_bypass_name() {
    use codeagent_plugin_permission::contracts::permission::PermissionDecision;
    for (name, expected, allowed) in [
        ("bypass", "bypassPermissions", true),
        ("bypassPermissions", "bypassPermissions", true),
        ("not-a-mode", "default", false),
    ] {
        let (paths, _root_dir) = write_settings(
            name,
            &format!(r#"{{"permissions":{{"defaultMode":"{name}"}}}}"#),
        );
        let runtime = runtime();
        let root = runtime.context();
        let environment = support::permission_evaluate::mount_environment(&root).await;
        let settings = root
            .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
            .await
            .unwrap();
        let permission = root
            .spawn(
                PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default())
                    .unwrap(),
            )
            .await
            .unwrap();

        // 新会话没有保存过模式时，默认模式来自配置文件。
        let mode_service = root
            .get::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
            .unwrap();
        let snapshot = mode_service
            .call_async(|s, _| async move { s.get_session_permission_mode(session()).await })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.binding.mode_id, expected, "{name}");

        // 没有允许规则的操作：bypass 模式放行，default 模式询问。
        let decision = evaluate_request(
            &root,
            PermissionConfig::default(),
            // 目录外的读取：bypass 放行，default 询问。没有路径的只读调用不是文件操作，不用于这里。
            request(
                "ask-tool",
                json!({"isReadOnly": true, "resolvedFilePath": "/outside/a.txt"}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            matches!(decision, PermissionDecision::Allow { .. }),
            allowed,
            "{name}: {decision:?}"
        );

        permission.dispose().await.unwrap();
        settings.dispose().await.unwrap();
        environment.dispose().await.unwrap();
    }
}

/// 生成一条会话规则的新增请求。
fn session_add_request(
    behavior: RuleBehavior,
    tool: &str,
    content: Option<&str>,
) -> AddPermissionRuleRequest {
    AddPermissionRuleRequest {
        source: PermissionRuleSource::Session,
        behavior,
        rule_value: PermissionRuleValue {
            tool_name: tool.into(),
            rule_content: content.map(str::to_owned),
        },
        directory: None,
        workspace: None,
        session_id: Some(session()),
    }
}

/// 生成一条会话规则的删除请求。
fn session_delete_request(behavior: RuleBehavior, raw: &str) -> DeletePermissionRuleRequest {
    DeletePermissionRuleRequest {
        source: PermissionRuleSource::Session,
        behavior,
        raw_rule_string: raw.into(),
        directory: None,
        workspace: None,
        session_id: Some(session()),
    }
}

/// SDV for session rules used through the rule service.
/// # Brief
/// A session rule takes effect at once and never reaches the settings file; list with a session id
/// returns the configured rules and the session rules; a session allow rule does not override a
/// configured deny rule; delete removes the rule; requests that misuse the session id are rejected.
#[tokio::test]
async fn sdv_session_rules_through_rule_service() {
    let (paths, root_dir) =
        write_settings("session-rules", r#"{"permissions":{"deny":["deny-tool"]}}"#);
    let runtime = runtime();
    let root = runtime.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let permission = root
        .spawn(
            PreparedPlugin::prepare(PermissionEvaluatePlugin, PermissionConfig::default()).unwrap(),
        )
        .await
        .unwrap();

    // 会话规则立即参与该会话的判断。
    let added = add_rule(
        &root,
        session_add_request(RuleBehavior::Allow, "Bash", Some("git status")),
    )
    .await
    .unwrap();
    assert!(added.success);
    assert_eq!(added.rule.source, "session");
    assert_eq!(added.rule.raw_rule_string, "Bash(git status)");
    let git = json!({ "command": "git status", "isReadOnly": false });
    assert!(matches!(
        evaluate_request(
            &root,
            PermissionConfig::default(),
            request("Bash", git.clone())
        )
        .await
        .unwrap(),
        PermissionDecision::Allow { .. }
    ));
    // 会话规则只保存在内存里，配置文件保持原样。
    let written = std::fs::read_to_string(root_dir.join("user/settings.json")).unwrap();
    assert!(!written.contains("git status"), "{written}");

    // 带会话 ID 的查询同时返回配置规则和会话规则；不带会话 ID 时只有配置规则。
    let with_session = list_rules(
        &root,
        ListPermissionRulesQuery {
            session_id: Some(session()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let raw_of = |rules: &[PermissionRuleItem], source: &str| -> Vec<String> {
        rules
            .iter()
            .filter(|rule| rule.source == source)
            .map(|rule| rule.raw_rule_string.clone())
            .collect()
    };
    assert_eq!(raw_of(&with_session, "userSettings"), ["deny-tool"]);
    assert_eq!(raw_of(&with_session, "session"), ["Bash(git status)"]);
    let without_session = list_rules(&root, ListPermissionRulesQuery::default())
        .await
        .unwrap();
    assert!(raw_of(&without_session, "session").is_empty());

    // 各层规则合并判断：会话里的允许规则不能覆盖配置里的拒绝规则。
    add_rule(
        &root,
        session_add_request(RuleBehavior::Allow, "deny-tool", None),
    )
    .await
    .unwrap();
    assert!(matches!(
        evaluate_request(
            &root,
            PermissionConfig::default(),
            request("deny-tool", json!({}))
        )
        .await
        .unwrap(),
        PermissionDecision::Deny { .. }
    ));
    // 行为过滤同时作用于配置规则和会话规则。
    add_rule(
        &root,
        session_add_request(RuleBehavior::Deny, "Write", Some("secret.txt")),
    )
    .await
    .unwrap();
    let denied = list_rules(
        &root,
        ListPermissionRulesQuery {
            behavior: Some(RuleBehavior::Deny),
            session_id: Some(session()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(raw_of(&denied, "userSettings"), ["deny-tool"]);
    assert_eq!(raw_of(&denied, "session"), ["Write(secret.txt)"]);

    // 删除会话规则后它不再参与判断；再删一次报告规则不存在。
    assert!(
        delete_rule(
            &root,
            session_delete_request(RuleBehavior::Allow, "Bash(git status)")
        )
        .await
        .unwrap()
    );
    assert!(matches!(
        evaluate_request(&root, PermissionConfig::default(), request("Bash", git))
            .await
            .unwrap(),
        PermissionDecision::Ask(_)
    ));
    let missing = delete_rule(
        &root,
        session_delete_request(RuleBehavior::Allow, "Bash(git status)"),
    )
    .await
    .unwrap_err();
    assert!(matches!(missing, PermissionError::RuleNotFound(_)));

    // 会话来源必须带会话 ID，其他来源不能带，会话 ID 不能是空白。
    let mut requests = Vec::new();
    let mut request = session_add_request(RuleBehavior::Allow, "Read", None);
    request.session_id = None;
    requests.push(request);
    let mut request = session_add_request(RuleBehavior::Allow, "Read", None);
    request.session_id = Some("  ".into());
    requests.push(request);
    let mut request = add_request(PermissionRuleSource::UserSettings, "Read", None);
    request.session_id = Some(session());
    requests.push(request);
    for request in requests {
        let error = add_rule(&root, request).await.unwrap_err();
        assert_eq!(error.http_status(), 400, "{error:?}");
    }
    let mut request = delete_request(PermissionRuleSource::LocalSettings, "Read");
    request.session_id = Some(session());
    assert_eq!(
        delete_rule(&root, request).await.unwrap_err().http_status(),
        400
    );
    let written = std::fs::read_to_string(root_dir.join("user/settings.json")).unwrap();
    assert!(!written.contains("Read"), "{written}");

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}
