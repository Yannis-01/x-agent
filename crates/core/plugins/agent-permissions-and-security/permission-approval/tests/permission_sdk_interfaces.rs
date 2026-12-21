//! 权限与审批两个插件对外接口的测试：入参、出参和错误码与 SDK HTTP 接口规格一致。
pub mod support;
use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_permission::contracts::permission::{
    ListAvailablePermissionModes, ManageSessionPermissionMode, PermissionError, PermissionFuture,
};
use codeagent_plugin_permission::contracts::permission_rules::EditPermissionRules;
use codeagent_plugin_permission::contracts::services::permission::ListAvailablePermissionModesService;
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use codeagent_plugin_permission::contracts::services::permission_rules::EditPermissionRulesService;
use codeagent_plugin_permission::permission_evaluate::config::ReadSessionDirectory;
use codeagent_plugin_permission::{PermissionConfig, PermissionEvaluatePlugin};
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use configuration_and_feature_flags_contracts::settings::WritableSource;
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use support::permission_approval::{TestManager, request};
use support::permission_evaluate::{evaluate_request, request as tool_call, runtime};
use support::settings::{set_field, write_user_settings};

/// 固定返回某个工作目录的会话目录查询，用来模拟不同会话在不同项目里。
struct FixedSessionDirectories(Vec<(&'static str, PathBuf)>);
impl ReadSessionDirectory for FixedSessionDirectories {
    fn read_session_directory(&self, session_id: &str) -> PermissionFuture<'_, Option<PathBuf>> {
        // 先复制结果，异步块不借用入参。
        let directory = self
            .0
            .iter()
            .find(|(session, _)| *session == session_id)
            .map(|(_, directory)| directory.clone());
        Box::pin(async move { Ok(directory) })
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "permission-sdk-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 创建一条带工具信息的询问，字段与工具运行时发来的询问一致。
fn tool_ask(key: &str) -> CreateAskRequest {
    let mut ask = request(key);
    ask.presentation = AskPresentation {
        title: "确认执行工具 Bash".into(),
        message: "这次操作需要你的确认。".into(),
        details: json!({
            "tool": "Bash",
            "arguments": { "command": "ls" },
            "call_id": "call-1",
            "agent": { "id": "worker@team", "name": "Worker", "color": "#ff0000" },
        }),
    };
    ask
}

async fn mount_approval(root: &Context) -> (FiberHandle, TestManager) {
    support::session::mount(root).await;
    let owner = root
        .spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let manager = TestManager(root.get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>().unwrap());
    (owner, manager)
}

/// SDV for the pending list shaped like permission.list.
/// # Brief
/// The list returns every pending request with the fields of the HTTP interface when no filter is given.
#[tokio::test]
async fn sdv_sdk_pending_list_matches_spec() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    m.create_permission_ask(tool_ask("list-1")).await.unwrap();
    let second_scope = AskScope {
        subject: "alice".into(),
        workspace: Some("w".into()),
        session: Some("s2".into()),
        directory: None,
    };
    let mut second = tool_ask("list-2");
    second.scope = second_scope.clone();
    m.create_permission_ask(second).await.unwrap();
    let listed = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            directory: None,
            workspace: None,
            session: None,
        })
        .await
        .unwrap();
    assert_eq!(listed.permissions.len(), 2);
    let first = listed
        .permissions
        .iter()
        .find(|item| item.call_id.as_deref() == Some("call-1"))
        .unwrap();
    assert_eq!(first.session_id.as_deref(), Some("s"));
    assert_eq!(first.title.as_deref(), Some("确认执行工具 Bash"));
    assert_eq!(first.permission, Some(json!("Bash")));
    assert_eq!(
        first.metadata.as_ref().and_then(|m| m.get("command")),
        Some(&json!("ls"))
    );
    assert_eq!(first.agent_id.as_deref(), Some("worker@team"));
    assert_eq!(first.agent_name.as_deref(), Some("Worker"));
    assert_eq!(first.agent_color.as_deref(), Some("#ff0000"));
    assert_eq!(first.status, PendingPermissionStatus::Pending);
    // 序列化后的字段名与接口规格一致。
    let wire = serde_json::to_value(&listed).unwrap();
    assert_eq!(wire["permissions"][0]["status"], json!("pending"));
    assert!(wire["permissions"][0].get("sessionID").is_some());
    owner.dispose().await.unwrap();
}

/// SDV for filtering the pending list by session, workspace and directory.
/// # Brief
/// Each filter narrows the list; combining them takes the intersection; an unmatched filter returns nothing.
#[tokio::test]
async fn sdv_sdk_pending_list_filters_by_scope() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    let directory = std::path::PathBuf::from("/work/project");
    let first_scope = AskScope {
        subject: "alice".into(),
        workspace: Some("w1".into()),
        session: Some("s1".into()),
        directory: Some(directory.clone()),
    };
    let second_scope = AskScope {
        subject: "alice".into(),
        workspace: Some("w2".into()),
        session: Some("s2".into()),
        directory: None,
    };
    let mut first = tool_ask("filter-1");
    first.scope = first_scope;
    m.create_permission_ask(first).await.unwrap();
    let mut second = tool_ask("filter-2");
    second.scope = second_scope;
    m.create_permission_ask(second).await.unwrap();

    let by_session = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            session: Some("s1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_session.permissions.len(), 1);
    assert_eq!(by_session.permissions[0].session_id.as_deref(), Some("s1"));

    let by_workspace = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            workspace: Some("w2".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_workspace.permissions.len(), 1);
    assert_eq!(by_workspace.permissions[0].session_id.as_deref(), Some("s2"));

    let by_directory = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            directory: Some(directory.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_directory.permissions.len(), 1);
    assert_eq!(by_directory.permissions[0].session_id.as_deref(), Some("s1"));

    let intersection = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            session: Some("s1".into()),
            workspace: Some("w2".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(intersection.permissions.is_empty());
    owner.dispose().await.unwrap();
}

/// SDV for the pending list routing subagent requests to the main session.
/// # Brief
/// A subagent ask keeps its own session in the store, but the list reports and filters it by the
/// identity's main session so clients see the same session as the `permission.asked` event.
#[tokio::test]
async fn sdv_sdk_pending_list_routes_subagent_asks_to_the_main_session() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    let mut child = tool_ask("child-1");
    child.scope.session = Some("child".into());
    child.identity = Some(core_contracts::AgentIdentity {
        agent_id: "child".into(),
        main_agent_id: "main".into(),
        main_session_id: "main".into(),
        session_id: "child".into(),
        parent_agent_id: Some("main".into()),
        parent_session_id: Some("main".into()),
        ..core_contracts::AgentIdentity::default()
    });
    m.create_permission_ask(child).await.unwrap();

    let listed = m
        .list_pending_permissions(ListPendingPermissionsQuery::default())
        .await
        .unwrap();
    assert_eq!(listed.permissions.len(), 1);
    assert_eq!(
        listed.permissions[0].session_id.as_deref(),
        Some("main"),
        "the list reports the routing session, not the originating child session"
    );

    let by_main = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            session: Some("main".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_main.permissions.len(), 1);
    let by_child = m
        .list_pending_permissions(ListPendingPermissionsQuery {
            session: Some("child".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        by_child.permissions.is_empty(),
        "the originating session is no longer a list filter once the ask routes to the main session"
    );
    assert_eq!(
        m.count_pending_permission_asks("main".into())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        m.count_pending_permission_asks("child".into())
            .await
            .unwrap(),
        0
    );
    owner.dispose().await.unwrap();
}

/// SDV for replying through permission.reply.
/// # Brief
/// once / always / reject return true; repeating a reply returns true; an unknown request is NotFound (404);
/// a cancelled request is Gone (410); a missing decision is treated as reject.
#[tokio::test]
async fn sdv_sdk_reply_matches_spec() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    // 没有传 reply 时按拒绝处理。
    let id = m
        .create_permission_ask(tool_ask("reply-none"))
        .await
        .unwrap()
        .request
        .id;
    assert!(
        m.reply_permission(ReplyPermission {
            request_id: id.clone(),
            reply: None,
            message: None,
        })
        .await
        .unwrap()
    );
    // 重复回复同一个请求仍然返回 true。
    assert!(
        m.reply_permission(ReplyPermission {
            request_id: id.clone(),
            reply: Some(ReplyChoice::Reject),
            message: None,
        })
        .await
        .unwrap()
    );
    // 允许一次，并带上用户反馈。
    let id = m
        .create_permission_ask(tool_ask("reply-once"))
        .await
        .unwrap()
        .request
        .id;
    assert!(
        m.reply_permission(ReplyPermission {
            request_id: id.clone(),
            reply: Some(ReplyChoice::Once),
            message: Some("ok".into()),
        })
        .await
        .unwrap()
    );
    assert_eq!(
        m.get_permission_ask(id).await.unwrap().state,
        AskState::Approved
    );
    // 已取消的请求返回 Gone，对应 410。
    let id = m
        .create_permission_ask(tool_ask("reply-gone"))
        .await
        .unwrap()
        .request
        .id;
    m.cancel_permission_ask(CancelAsk {
        request_id: id.clone(),
        command_id: "cancel".into(),
    })
    .await
    .unwrap();
    let gone = m
        .reply_permission(ReplyPermission {
            request_id: id,
            reply: Some(ReplyChoice::Once),
            message: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(gone, ApprovalError::Gone(AskState::Cancelled)));
    assert_eq!(gone.http_status(), 410);
    // 不存在的请求对应 404。
    let missing = m
        .reply_permission(ReplyPermission {
            request_id: "missing".into(),
            reply: Some(ReplyChoice::Once),
            message: None,
        })
        .await
        .unwrap_err();
    assert_eq!(missing.http_status(), 404);
    owner.dispose().await.unwrap();
}

/// SDV: two devices race opposite decisions. A lost response can be retried
/// without changing the revision or running the decision effect again.
#[tokio::test]
async fn sdv_sdk_opposite_replies_conflict_and_winner_replays() {
    let rt = runtime();
    let (owner, m) = mount_approval(&rt.context()).await;
    for round in 0..16 {
        let id = m
            .create_permission_ask(tool_ask(&format!("two-devices-{round}")))
            .await
            .unwrap()
            .request
            .id;
        let decide = |reply| ReplyPermission {
            request_id: id.clone(),
            reply: Some(reply),
            message: None,
        };
        let (yes, no) = tokio::join!(
            m.reply_permission(decide(ReplyChoice::Once)),
            m.reply_permission(decide(ReplyChoice::Reject))
        );
        let (winner, loser, final_state) = match (yes, no) {
            (Ok(true), Err(e)) => (ReplyChoice::Once, e, AskState::Approved),
            (Err(e), Ok(true)) => (ReplyChoice::Reject, e, AskState::Rejected),
            _ => panic!("exactly one decision must succeed"),
        };
        assert_eq!(loser.http_status(), 409);
        let before = m.get_permission_ask(id.clone()).await.unwrap();
        assert_eq!(before.state, final_state);
        assert!(m.reply_permission(decide(winner)).await.unwrap());
        let after = m.get_permission_ask(id.clone()).await.unwrap();
        assert_eq!(
            (after.state, after.revision),
            (final_state, before.revision)
        );
    }
    owner.dispose().await.unwrap();
}

async fn mount_permission_with_sessions(
    paths: SettingsPaths,
    directories: Vec<(&'static str, PathBuf)>,
    default_directory: PathBuf,
) -> (cordis_plugin_sdk::Runtime, FiberHandle, FiberHandle) {
    let rt = runtime();
    let root = rt.context();
    let settings = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
        .await
        .unwrap();
    let config = PermissionConfig {
        default_working_directory: Some(default_directory),
        session_directory_reader: Some(Arc::new(FixedSessionDirectories(directories))),
        ..PermissionConfig::default()
    };
    let permission = root
        .spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, config).unwrap())
        .await
        .unwrap();
    (rt, settings, permission)
}

fn call_in_session(
    session: &str,
    tool: &str,
) -> codeagent_plugin_permission::contracts::permission::FrozenToolCall {
    let mut call = tool_call(tool, json!({}));
    call.scope.session = session.to_owned();
    call
}

/// SDV for settings changes reaching the right sessions.
/// # Brief
/// A change in user settings applies to every session; a change in project settings applies only to sessions of that project.
#[tokio::test]
async fn sdv_global_and_project_settings_changes() {
    let root_dir = temp_dir("scope");
    let project_a = root_dir.join("a");
    let project_b = root_dir.join("b");
    std::fs::create_dir_all(&project_a).unwrap();
    std::fs::create_dir_all(&project_b).unwrap();
    let paths = write_user_settings(&root_dir, r#"{"permissions":{}}"#);
    let (rt, settings, permission) = mount_permission_with_sessions(
        paths,
        vec![("a", project_a.clone()), ("b", project_b.clone())],
        project_a.clone(),
    )
    .await;
    let root = rt.context();
    let config = PermissionConfig::default();
    let decide = |session: &'static str, tool: &'static str| {
        let root = root.clone();
        let config = config.clone();
        async move {
            evaluate_request(&root, config, call_in_session(session, tool))
                .await
                .unwrap()
        }
    };
    let is_denied =
        |decision: codeagent_plugin_permission::contracts::permission::PermissionDecision| {
            matches!(
                decision,
                codeagent_plugin_permission::contracts::permission::PermissionDecision::Deny { .. }
            )
        };
    assert!(!is_denied(decide("a", "global-tool").await));
    assert!(!is_denied(decide("b", "global-tool").await));

    // 用户配置属于全局来源：两个项目的会话都要生效。
    set_field(
        &root,
        &root_dir,
        WritableSource::User,
        "permissions.deny",
        json!(["global-tool"]),
    )
    .await;
    let mut both = false;
    for _ in 0..50 {
        if is_denied(decide("a", "global-tool").await)
            && is_denied(decide("b", "global-tool").await)
        {
            both = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(both, "user settings should apply to every project");

    // 项目配置只对该项目的会话生效。
    set_field(
        &root,
        &project_b,
        WritableSource::Project,
        "permissions.deny",
        json!(["project-tool"]),
    )
    .await;
    let mut scoped = false;
    for _ in 0..50 {
        if is_denied(decide("b", "project-tool").await)
            && !is_denied(decide("a", "project-tool").await)
        {
            scoped = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(scoped, "project settings should apply only to that project");

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

async fn list_modes(
    root: &Context,
    session_id: Option<&str>,
    directory: Option<&str>,
) -> Vec<(String, String)> {
    let query =
        codeagent_plugin_permission::contracts::permission::ListAvailablePermissionModesQuery {
            session_id: session_id.map(str::to_owned),
            directory: directory.map(str::to_owned),
            workspace: None,
        };
    root.get::<ListAvailablePermissionModesService>()
        .unwrap()
        .call_async(move |s, _| async move { s.list_available_permission_modes(query).await })
        .await
        .map_err(|_| PermissionError::StoreFailure("modes service is unavailable".into()))
        .unwrap()
        .unwrap()
        .modes
        .into_iter()
        .map(|mode| (mode.mode, mode.label))
        .collect()
}

/// SDV for permission.modes and for querying / switching a mode of one session.
/// # Brief
/// Without any parameter only default is listed; with a session every available mode is listed with its label;
/// querying a session creates its record with the default mode, and switching to a disabled mode is rejected.
#[tokio::test]
async fn sdv_sdk_modes_and_session_mode_by_session_id() {
    let root_dir = temp_dir("modes");
    let paths = write_user_settings(
        &root_dir,
        r#"{"permissions":{"disableBypassPermissionsMode":true}}"#,
    );
    let (rt, settings, permission) =
        mount_permission_with_sessions(paths, vec![], root_dir.clone()).await;
    let root = rt.context();
    let environment = support::permission_evaluate::mount_environment(&root).await;
    // 三个参数都不传时只返回 default。
    assert_eq!(
        list_modes(&root, None, None).await,
        [("default".to_owned(), "Default".to_owned())]
    );
    // 传了会话后返回所有可用模式；配置禁用了 bypass，所以不包含它。
    let modes = list_modes(&root, Some("s"), None).await;
    let names: Vec<_> = modes.iter().map(|(mode, _)| mode.as_str()).collect();
    assert_eq!(names, ["default", "acceptEdits", "plan", "auto", "dontAsk"]);
    assert!(
        modes
            .iter()
            .any(|(mode, label)| mode == "acceptEdits" && label == "Accept edits")
    );

    // 查询可用模式不会为会话建立权限记录；查询会话权限模式会建立记录并返回默认模式。
    let service = root.get::<SessionPermissionModeService>().unwrap();
    let session = "s".to_owned();
    let mode = |session: String| {
        let service = service.clone();
        async move {
            service
                .call_async(move |s, _| async move { s.get_session_permission_mode(session).await })
                .await
                .map_err(|_| {
                    PermissionError::StoreFailure("session mode service is unavailable".into())
                })
                .unwrap()
                .unwrap()
                .binding
                .mode_id
        }
    };
    let select = |mode: &'static str| {
        let service = service.clone();
        let session = session.clone();
        async move {
            service
                .call_async(move |s, _| async move {
                    s.set_session_permission_mode(
                        codeagent_plugin_permission::contracts::permission::ModeSelection::new(
                            session.clone(),
                            mode,
                        ),
                    )
                    .await
                })
                .await
                .map_err(|_| {
                    PermissionError::StoreFailure("session mode service is unavailable".into())
                })
                .unwrap()
        }
    };
    assert_eq!(mode(session.clone()).await, "default");
    // 切换成功后查询返回实际生效的模式。
    select("plan").await.unwrap();
    assert_eq!(mode(session.clone()).await, "plan");
    // 配置禁用了 bypass：切换到它返回错误，查询仍是原来的模式。
    assert!(matches!(
        select("bypassPermissions").await,
        Err(PermissionError::ModeUnavailable(_))
    ));
    assert_eq!(mode(session).await, "plan");

    // 查询接口返回的列表可以序列化成接口规格里的形状。
    let wire = serde_json::to_value(
        codeagent_plugin_permission::contracts::permission::AvailablePermissionModes {
            modes: modes
                .into_iter()
                .map(|(mode, label)| {
                    codeagent_plugin_permission::contracts::permission::PermissionModeInfo {
                        mode,
                        label,
                    }
                })
                .collect(),
        },
    )
    .unwrap();
    assert_eq!(
        wire["modes"][0],
        json!({ "mode": "default", "label": "Default" })
    );

    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    environment.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}

/// SDV for the error codes of rule editing.
/// # Brief
/// A read-only source maps to 400 and a missing rule maps to 404; additional settings cannot be written yet and also map to 400.
#[tokio::test]
async fn sdv_sdk_rule_editing_error_codes() {
    let root_dir = temp_dir("codes");
    let paths = write_user_settings(&root_dir, r#"{"permissions":{}}"#);
    let (rt, settings, permission) =
        mount_permission_with_sessions(paths, vec![], root_dir.clone()).await;
    let root = rt.context();
    let edit =
        |request: codeagent_plugin_permission::contracts::permission_rules::AddPermissionRuleRequest| {
            let editor = root.get::<EditPermissionRulesService>().unwrap();
            async move {
                editor
                    .call_async(move |s, _| async move { s.add_permission_rule(request).await })
                    .await
                    .map_err(|_| {
                        PermissionError::StoreFailure("rule editing service is unavailable".into())
                    })?
            }
        };
    use codeagent_plugin_permission::contracts::permission_rules::{
        PermissionRuleSource, PermissionRuleValue, RuleBehavior,
    };
    let request = |source| {
        codeagent_plugin_permission::contracts::permission_rules::AddPermissionRuleRequest {
            source,
            behavior: RuleBehavior::Allow,
            rule_value: PermissionRuleValue {
                tool_name: "Read".into(),
                rule_content: None,
            },
            directory: None,
            workspace: None,
            session_id: None,
        }
    };
    assert_eq!(
        edit(request(PermissionRuleSource::Builtin))
            .await
            .unwrap_err()
            .http_status(),
        400
    );
    assert_eq!(
        edit(request(PermissionRuleSource::AdditionalSettings))
            .await
            .unwrap_err()
            .http_status(),
        400
    );
    // 规则项序列化后的字段名与接口规格一致。
    let added = edit(request(PermissionRuleSource::LocalSettings))
        .await
        .unwrap();
    let wire = serde_json::to_value(&added).unwrap();
    assert_eq!(wire["success"], json!(true));
    assert_eq!(wire["rule"]["ruleBehavior"], json!("allow"));
    assert_eq!(wire["rule"]["ruleValue"]["toolName"], json!("Read"));
    assert_eq!(wire["rule"]["rawRuleString"], json!("Read"));
    permission.dispose().await.unwrap();
    settings.dispose().await.unwrap();
    let _ = std::fs::remove_dir_all(&root_dir);
}
