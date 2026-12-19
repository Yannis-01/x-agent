//! 额外工作目录：会话级目录的登记、继承、增删和清理，配置里的目录及其来源，以及它们参与权限判断。
pub mod support;
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService;
use codeagent_plugin_permission::contracts::services::permission::{
    CordisGetPermissionCheckRules, CordisGetPermissionMode,
};
use codeagent_plugin_permission::permission_evaluate::additional_directories::SessionAdditionalDirectories;
use codeagent_plugin_permission::permission_evaluate::config::{
    AdditionalDirectoryLayer, PermissionSettings, ReadPermissionSettings,
};
use codeagent_plugin_permission::permission_evaluate::read_permission_settings::permission_settings_from_effective;
use codeagent_plugin_permission::{EvaluatePermission, PermissionConfig};
use context_management_contracts::EventEnvelope;
use context_management_contracts::session::service::session::events::{
    SessionClosedEvent, SessionCreatedEvent,
};
use context_management_contracts::session::session::events::{
    SessionCloseReason, SessionClosedPayload, SessionCreatedPayload,
};
use cordis_plugin_sdk::{Context, DispatchMode, EventRouting, ServiceRef};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use support::permission_evaluate::{mount_permission_with, runtime, session, session_modes};

/// 测试用统一外层：会话标识写在 `session_id`，业务属性不再带会话。
fn session_envelope<P>(session_id: &str, properties: P) -> EventEnvelope<P> {
    EventEnvelope::new(
        "00000000-0000-7000-8000-000000000000",
        "test",
        "1970-01-01T00:00:00.000Z",
        properties,
    )
    .with_session_id(session_id)
}

/// 一个位于临时目录下、已经创建好的绝对路径；同一个名字总是指向同一个目录。
fn absolute(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("codex-extra-{name}"));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn directory_source(source: AdditionalDirectorySource) -> &'static str {
    source.name()
}

fn manager(root: &Context) -> ServiceRef<AdditionalDirectoriesService> {
    root.get::<AdditionalDirectoriesService>().unwrap()
}

/// 会话当前的额外工作目录：路径和来源。
async fn listed(root: &Context, session_id: &str) -> Vec<(String, &'static str)> {
    manager(root)
        .call_async(|m, _| {
            let session_id = session_id.to_owned();
            async move { m.list_additional_directories(&session_id, None).await }
        })
        .await
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|directory| {
            (
                directory.path.to_string_lossy().into_owned(),
                directory_source(directory.source),
            )
        })
        .collect()
}

/// 发布“会话已创建”事件，请求参数与创建会话的接口传入的一致。
async fn created(root: &Context, session_id: &str, params: Value) {
    let mut values: BTreeMap<String, Value> = BTreeMap::new();
    if let Some(fields) = params.as_object() {
        values.extend(fields.clone());
    }
    let dispatch = root
        .dispatch::<SessionCreatedEvent>(
            EventRouting::Broadcast,
            session_envelope(
                session_id,
                SessionCreatedPayload {
                    cwd: PathBuf::new(),
                    params: values,
                    parent_session_id: None,
                    parent_type: Default::default(),
                },
            ),
            DispatchMode::Emit,
        )
        .unwrap();
    dispatch.emit_contained(|_| {}).unwrap();
}

/// 发布“会话已关闭”事件。
async fn closed(root: &Context, session_id: &str) {
    let dispatch = root
        .dispatch::<SessionClosedEvent>(
            EventRouting::Broadcast,
            session_envelope(
                session_id,
                SessionClosedPayload {
                    cwd: None,
                    reason: SessionCloseReason::UserRequest,
                    parent_session_id: None,
                    parent_type: None,
                },
            ),
            DispatchMode::Emit,
        )
        .unwrap();
    dispatch.emit_contained(|_| {}).unwrap();
}

async fn add(
    root: &Context,
    session_id: &str,
    path: &str,
    persist: bool,
) -> Result<(), PermissionError> {
    manager(root)
        .call_async(move |m, _| {
            let request = AddAdditionalDirectory {
                session_id: session_id.to_owned(),
                path: PathBuf::from(path),
                persist,
                directory: None,
            };
            async move { m.add_additional_directory(request).await.map(|_| ()) }
        })
        .await
        .unwrap()
}

async fn remove(
    root: &Context,
    session_id: &str,
    path: &str,
    persist: bool,
) -> Result<(), PermissionError> {
    manager(root)
        .call_async(move |m, _| {
            let request = RemoveAdditionalDirectory {
                session_id: session_id.to_owned(),
                path: PathBuf::from(path),
                persist,
                directory: None,
            };
            async move { m.remove_additional_directory(request).await.map(|_| ()) }
        })
        .await
        .unwrap()
}

struct FixedSettings(PermissionSettings);
impl ReadPermissionSettings for FixedSettings {
    fn read_permission_settings(
        &self,
        _: Option<&std::path::Path>,
    ) -> PermissionFuture<'_, PermissionSettings> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

/// 挂载权限插件；`configured` 是各层配置里的额外工作目录。
async fn mounted(configured: Vec<AdditionalDirectoryLayer>) -> Context {
    let runtime = runtime();
    let root = runtime.context();
    mount_permission_with(
        &root,
        PermissionConfig {
            settings_reader: Some(Arc::new(FixedSettings(PermissionSettings {
                additional_directories: configured
                    .iter()
                    .flat_map(|layer| layer.directories.clone())
                    .collect(),
                additional_directory_layers: configured,
                ..PermissionSettings::default()
            }))),
            ..PermissionConfig::default()
        },
    )
    .await;
    root
}

/// SDV for the session directory store.
/// # Brief
/// Only absolute paths are kept, the same directory is kept once, and removing or closing a session
/// drops its directories.
#[test]
fn sdv_session_store_keeps_absolute_directories_once() {
    let store = SessionAdditionalDirectories::default();
    store.set(
        "s",
        vec![absolute("a"), PathBuf::from("relative"), PathBuf::from("")],
    );
    assert_eq!(store.get("s"), [absolute("a")]);
    assert!(!store.insert("s", absolute("a").join(".")));
    assert_eq!(store.get("s"), [absolute("a")]);
    assert!(store.insert("s", absolute("b")));
    assert_eq!(store.get("s"), [absolute("a"), absolute("b")]);
    assert!(store.remove("s", &absolute("a")));
    assert!(!store.remove("s", &absolute("a")));
    assert!(store.get("other").is_empty());
    store.remove_session("s");
    assert!(store.get("s").is_empty());
}

/// SDV for directories carried by session creation.
/// # Brief
/// The additionalDirectories of the session/created request become session directories, relative
/// entries are dropped, and a child session without its own directories inherits its parent's.
#[tokio::test]
async fn sdv_created_session_carries_directories_and_children_inherit_them() {
    let root = mounted(vec![]).await;
    created(
        &root,
        "parent",
        json!({"additionalDirectories": [absolute("a"), "relative", 7]}),
    )
    .await;
    assert_eq!(
        listed(&root, "parent").await,
        [(absolute("a").to_string_lossy().into_owned(), "session")]
    );

    created(&root, "child", json!({"parentId": "parent"})).await;
    assert_eq!(listed(&root, "child").await, listed(&root, "parent").await);

    // 子会话自己带了目录时不继承。
    created(
        &root,
        "own",
        json!({"parentId": "parent", "additionalDirectories": [absolute("own")]}),
    )
    .await;
    assert_eq!(
        listed(&root, "own").await,
        [(absolute("own").to_string_lossy().into_owned(), "session")]
    );

    // 父会话的目录在子会话创建之后才变化时，子会话保留创建时继承到的目录。
    add(&root, "parent", &absolute("later").to_string_lossy(), false)
        .await
        .unwrap();
    assert_eq!(listed(&root, "child").await.len(), 1);
    assert_eq!(listed(&root, "parent").await.len(), 2);
}

/// SDV for adding and removing session directories.
/// # Brief
/// An added directory that is not persisted belongs to the session only, a relative path is rejected,
/// and removing an unknown directory reports that it was not found.
#[tokio::test]
async fn sdv_session_directories_are_added_and_removed() {
    let root = mounted(vec![]).await;
    let first = session();
    let second = "other".to_owned();
    add(&root, &first, &absolute("a").to_string_lossy(), false)
        .await
        .unwrap();
    assert_eq!(listed(&root, &first).await.len(), 1);
    // 只对目标会话生效。
    assert!(listed(&root, &second).await.is_empty());

    let error = add(&root, &first, "relative", false).await.unwrap_err();
    assert!(matches!(error, PermissionError::InvalidRequest(_)));
    // 空路径按“路径为空”返回，不与相对路径混在一起。
    let error = add(&root, &first, "   ", false).await.unwrap_err();
    assert_eq!(error, PermissionError::EmptyDirectoryPath);
    assert_eq!(error.http_status(), 400);
    // 不存在的目录不会被登记：校验失败并给出可读的提示。
    let missing = std::env::temp_dir().join("codex-extra-missing-directory");
    let _ = std::fs::remove_dir_all(&missing);
    let error = add(&root, &first, &missing.to_string_lossy(), false)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        PermissionError::DirectoryPathNotFound(missing.to_string_lossy().into_owned())
    );
    assert_eq!(error.http_status(), 400);
    assert!(listed(&root, &first).await.len() == 1);
    // 路径存在但不是目录。
    let file = std::env::temp_dir().join("codex-extra-not-a-directory-file");
    let _ = std::fs::remove_dir_all(&file);
    std::fs::write(&file, "").unwrap();
    let error = add(&root, &first, &file.to_string_lossy(), false)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        PermissionError::NotADirectory(file.to_string_lossy().into_owned())
    );
    // 没有挂载配置模块时不能持久化。
    let error = add(&root, &first, &absolute("b").to_string_lossy(), true)
        .await
        .unwrap_err();
    assert!(matches!(error, PermissionError::StoreFailure(_)));

    remove(&root, &first, &absolute("a").to_string_lossy(), false)
        .await
        .unwrap();
    assert!(listed(&root, &first).await.is_empty());
    let error = remove(&root, &first, &absolute("a").to_string_lossy(), false)
        .await
        .unwrap_err();
    assert!(matches!(error, PermissionError::DirectoryNotFound(_)));
}

/// SDV for the working-directory containment check.
/// # Brief
/// A directory that is already inside the session working directory is refused, and the request
/// names that working directory in the error.
#[tokio::test]
async fn sdv_adding_a_directory_inside_the_working_directory_is_refused() {
    let working = absolute("working");
    let runtime = runtime();
    let root = runtime.context();
    mount_permission_with(
        &root,
        PermissionConfig {
            default_working_directory: Some(working.clone()),
            ..PermissionConfig::default()
        },
    )
    .await;
    let session_id = session();
    let nested = working.join("nested");
    std::fs::create_dir_all(&nested).unwrap();

    let error = add(&root, &session_id, &nested.to_string_lossy(), false)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        PermissionError::DirectoryAlreadyInWorkingDirectory(
            nested.to_string_lossy().into_owned(),
            working.to_string_lossy().into_owned()
        )
    );
    assert_eq!(error.http_status(), 400);
    assert!(listed(&root, &session_id).await.is_empty());
}

/// SDV for directories that come from settings files.
/// # Brief
/// Directories from every settings layer are listed with their source, and a directory that comes from
/// a layer the interface cannot write is refused with its source named.
#[tokio::test]
async fn sdv_configured_directories_keep_their_source() {
    let root = mounted(vec![
        AdditionalDirectoryLayer {
            source: AdditionalDirectorySource::UserSettings,
            directories: vec![absolute("user")],
        },
        AdditionalDirectoryLayer {
            source: AdditionalDirectorySource::ProjectSettings,
            directories: vec![absolute("project")],
        },
    ])
    .await;
    assert_eq!(
        listed(&root, &session()).await,
        [
            (
                absolute("user").to_string_lossy().into_owned(),
                "userSettings"
            ),
            (
                absolute("project").to_string_lossy().into_owned(),
                "projectSettings"
            ),
        ]
    );

    // 持久化删除：项目级配置只能手工编辑，接口拒绝并说明来源。
    let error = remove(
        &root,
        &session(),
        &absolute("project").to_string_lossy(),
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error,
        PermissionError::DirectoryNotRemovable(
            "projectSettings".into(),
            absolute("project").to_string_lossy().into_owned()
        )
    );
    assert_eq!(error.http_status(), 400);
    assert_eq!(listed(&root, &session()).await.len(), 2);

    // 持久化删除用户级配置里的目录需要配置模块可写。
    let error = remove(&root, &session(), &absolute("user").to_string_lossy(), true)
        .await
        .unwrap_err();
    assert!(matches!(error, PermissionError::StoreFailure(_)));
    assert_eq!(listed(&root, &session()).await.len(), 2);

    // 不持久化删除：配置里的目录只对该会话移除，来源不限，其他会话不受影响。
    remove(
        &root,
        &session(),
        &absolute("project").to_string_lossy(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        listed(&root, &session()).await,
        [(
            absolute("user").to_string_lossy().into_owned(),
            "userSettings"
        )]
    );
    assert_eq!(listed(&root, "other").await.len(), 2);
}

/// SDV for the session close event.
/// # Brief
/// Closing a session drops its session directories; the directories of other sessions remain.
#[tokio::test]
async fn sdv_closed_session_loses_its_session_directories() {
    let root = mounted(vec![]).await;
    let first = session();
    add(&root, &first, &absolute("a").to_string_lossy(), false)
        .await
        .unwrap();
    add(&root, "other", &absolute("a").to_string_lossy(), false)
        .await
        .unwrap();
    closed(&root, &first).await;
    assert!(listed(&root, &first).await.is_empty());
    assert_eq!(listed(&root, "other").await.len(), 1);
}

/// SDV for session directories in the permission decision.
/// # Brief
/// In acceptEdits mode a write inside a session directory is allowed like a write inside the working
/// directory; without the session directory the same write asks.
#[tokio::test]
async fn sdv_session_directories_extend_the_allowed_directories() {
    let root = mounted(vec![]).await;
    support::permission_evaluate::open(&root, "acceptEdits").await;
    let target = absolute("a").join("file.txt");
    let request = support::permission_evaluate::request(
        "Write",
        json!({"isReadOnly": false, "resolvedFilePath": target.to_string_lossy()}),
    );
    async fn evaluate(
        root: &Context,
        request: FrozenToolCall,
        directories: Option<Arc<SessionAdditionalDirectories>>,
    ) -> Result<PermissionDecision, PermissionError> {
        EvaluatePermission::new(
            Arc::new(CordisGetPermissionMode(root.clone())),
            Arc::new(CordisGetPermissionCheckRules(root.clone())),
            session_modes(root),
            PermissionConfig {
                session_additional_directories: directories,
                ..PermissionConfig::default()
            },
        )
        .evaluate_permission(request)
        .await
    }
    assert!(matches!(
        evaluate(&root, request.clone(), None).await.unwrap(),
        PermissionDecision::Ask(_)
    ));
    let store = Arc::new(SessionAdditionalDirectories::default());
    store.set(&session(), vec![absolute("a")]);
    assert!(matches!(
        evaluate(&root, request, Some(store)).await.unwrap(),
        PermissionDecision::Allow { .. }
    ));
}

/// SDV for a configured directory removed from one session only.
/// # Brief
/// In acceptEdits mode a write into a configured directory is allowed; after the session records
/// that directory as removed, the same write asks again.
#[tokio::test]
async fn sdv_session_only_removal_stops_the_configured_directory_from_applying() {
    let configured = PermissionSettings {
        additional_directories: vec![absolute("a")],
        additional_directory_layers: vec![AdditionalDirectoryLayer {
            source: AdditionalDirectorySource::UserSettings,
            directories: vec![absolute("a")],
        }],
        ..PermissionSettings::default()
    };
    let runtime = runtime();
    let root = runtime.context();
    mount_permission_with(
        &root,
        PermissionConfig {
            settings_reader: Some(Arc::new(FixedSettings(configured))),
            ..PermissionConfig::default()
        },
    )
    .await;
    support::permission_evaluate::open(&root, "acceptEdits").await;
    let request = support::permission_evaluate::request(
        "Write",
        json!({
            "isReadOnly": false,
            "resolvedFilePath": absolute("a").join("file.txt").to_string_lossy(),
        }),
    );
    let store = Arc::new(SessionAdditionalDirectories::default());
    async fn evaluate(
        root: &Context,
        request: FrozenToolCall,
        store: Arc<SessionAdditionalDirectories>,
    ) -> Result<PermissionDecision, PermissionError> {
        EvaluatePermission::new(
            Arc::new(CordisGetPermissionMode(root.clone())),
            Arc::new(CordisGetPermissionCheckRules(root.clone())),
            session_modes(root),
            PermissionConfig {
                settings_reader: Some(Arc::new(FixedSettings(PermissionSettings {
                    additional_directories: vec![absolute("a")],
                    ..PermissionSettings::default()
                }))),
                session_additional_directories: Some(store),
                ..PermissionConfig::default()
            },
        )
        .evaluate_permission(request)
        .await
    }
    assert!(matches!(
        evaluate(&root, request.clone(), Arc::clone(&store))
            .await
            .unwrap(),
        PermissionDecision::Allow { .. }
    ));
    store.exclude(&session(), absolute("a"));
    assert!(store.is_excluded(&session(), &absolute("a")));
    assert!(!store.is_excluded("other", &absolute("a")));
    assert!(matches!(
        evaluate(&root, request, store).await.unwrap(),
        PermissionDecision::Ask(_)
    ));
}

/// SDV for parsing additionalDirectories from settings.
/// # Brief
/// Only absolute path strings take effect; objects, numbers and relative paths are ignored.
#[test]
fn sdv_settings_keep_only_absolute_directory_strings() {
    let effective = json!({"permissions": {"additionalDirectories": [
        absolute("a").to_string_lossy(),
        "relative", {}, 7, ""
    ]}});
    let settings = permission_settings_from_effective(&effective);
    assert_eq!(settings.additional_directories, [absolute("a")]);
    assert!(settings.additional_directory_layers.is_empty());
}

/// SDV for the default of the permission explainer switch.
/// # Brief
/// The explainer is on unless the top level switch is the boolean false; a missing key, null and
/// a non-boolean value all keep it on.
#[test]
fn sdv_settings_explainer_defaults_to_enabled() {
    for effective in [
        json!({}),
        json!({"permissionExplainerEnabled": null}),
        json!({"permissionExplainerEnabled": "false"}),
        json!({"permissionExplainerEnabled": true}),
    ] {
        assert!(
            permission_settings_from_effective(&effective).explainer_enabled,
            "effective: {effective}"
        );
    }
    assert!(
        !permission_settings_from_effective(&json!({"permissionExplainerEnabled": false}))
            .explainer_enabled
    );
}
