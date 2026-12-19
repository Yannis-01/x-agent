//! 验证 Launcher、常驻客户端和普通设备的模型作用域与工作区边界。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_session_management::codeagent::session::config::SessionConfig;
use codeagent_plugin_session_management::codeagent::session_meta::SessionMetaConfig;
use codeagent_plugin_session_management::codeagent::transcript::Transcript;
use codeagent_plugin_session_management::codeagent::transcript_jsonl::JsonlStoreConfig;
use codeagent_plugin_session_management::plugin::codeagent::session::SessionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::session_meta::SessionMetaPlugin;
use codeagent_plugin_session_management::plugin::codeagent::transcript_jsonl::TranscriptJsonl;
use codeagent_plugin_session_management::storage::SqliteStore;
use context_management_contracts::SessionId;
use context_management_contracts::session::CreateSessionParams;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_rs::FiberState;
use core_contracts::{ModelRouteScope, PluginId};
use std::path::Path;

async fn mount_session_stack(runtime: &mut BuiltinRuntime, data_dir: &Path) -> SessionPlugin {
    runtime
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await
        .unwrap();
    let transcript_store = runtime
        .mount(
            PluginId::from("transcript-jsonl"),
            TranscriptJsonl,
            JsonlStoreConfig::new(data_dir.join(".cac")),
        )
        .await
        .unwrap();
    assert_eq!(transcript_store, FiberState::Active);
    runtime
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(data_dir.join(".cac")),
                db_path: Some(data_dir.join("session_meta.db")),
            },
        )
        .await
        .unwrap();
    let session_plugin = SessionPlugin::default();
    runtime
        .mount_service::<_, SessionService>(
            session_plugin.clone(),
            SessionConfig {
                config_home: data_dir.join(".cac"),
                ..SessionConfig::from_env()
            },
        )
        .await
        .unwrap();
    session_plugin
}

async fn create_session(runtime: &BuiltinRuntime, directory: &Path) {
    runtime
        .context()
        .get::<SessionService>()
        .unwrap()
        .call_async(move |sessions, _| async move {
            sessions
                .api
                .create_session(CreateSessionParams {
                    session_id: Some(SessionId::from("00000000-0000-4000-8000-000000000014")),
                    cwd: Some(directory.to_path_buf()),
                    ..Default::default()
                })
                .await
        })
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn settings_workspace_resolver_keeps_device_writes_within_owned_roots() {
    use core_runtime_services::http_server::RequestPrincipal;
    let store = SqliteStore::open_in_memory().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_str().unwrap();
    store
        .create_workspace("workspace", "owner", path, "policy", "now")
        .unwrap();
    let runtime = BuiltinRuntime::new();
    let resolve = settings_workspace_resolver(store, runtime.context()).0;
    let device = |id: &str| RequestPrincipal::Device {
        owner_id: id.to_owned(),
    };
    for (id, root) in [(Some("workspace"), None), (None, Some(path))] {
        assert_eq!(
            resolve(&device("owner"), id, root).unwrap(),
            directory.path()
        );
        assert_eq!(
            resolve(&device("other"), id, root),
            Err(WorkspaceConfigScopeError::NotFound)
        );
    }
    let other = tempfile::tempdir().unwrap();
    let unregistered = other.path().to_str();
    assert_eq!(
        resolve(&device("owner"), None, unregistered),
        Err(WorkspaceConfigScopeError::NotFound)
    );
    assert_eq!(
        resolve(&RequestPrincipal::Launcher, None, unregistered).unwrap(),
        other.path()
    );
}

#[test]
fn registered_model_workspace_scope_wins_before_directory_fallbacks() {
    let store = SqliteStore::open_in_memory().unwrap();
    let directory = tempfile::tempdir().unwrap();
    store
        .create_workspace(
            "workspace",
            "owner",
            directory.path().to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let state = ServerState::with_storage(store);
    let scope =
        authorize_model_catalog_scope(&state, None, None, Some(directory.path().to_str().unwrap()))
            .unwrap();
    assert_eq!(
        scope,
        Some(ModelRouteScope::new("owner", Some("workspace".into())))
    );
}

#[tokio::test]
async fn launcher_catalog_for_an_unregistered_directory_is_independent_of_open_sessions() {
    use crate::model_http::{ModelCatalogQuery, ModelHttpError, resolve_catalog_scope};
    use codeagent_plugin_model_selection::CatalogCaller;

    let data = tempfile::tempdir().unwrap();
    let directory = data.path().join("project");
    std::fs::create_dir(&directory).unwrap();
    let mut runtime = BuiltinRuntime::new();
    mount_session_stack(&mut runtime, data.path()).await;
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.auth_token = Some("launcher".into());
    state.desktop_install_bin = Some(data.path().join("bin"));
    state.bind_lifecycle_context(runtime.context());
    let launcher = CatalogCaller {
        owner: None,
        launcher: true,
        native_resident: false,
    };
    let mut query = ModelCatalogQuery {
        directory: None,
        workspace: None,
        refresh: false,
    };
    let global = resolve_catalog_scope((&state).into(), launcher, &query, true)
        .await
        .unwrap();
    assert_eq!(global.scope, None);

    query.directory = Some(directory.to_string_lossy().into_owned());
    let before = resolve_catalog_scope((&state).into(), launcher, &query, true)
        .await
        .unwrap();
    assert_eq!(before.scope, global.scope);
    create_session(&runtime, &directory).await;
    let after = resolve_catalog_scope((&state).into(), launcher, &query, true)
        .await
        .unwrap();
    assert_eq!(after.scope, global.scope);
    assert!(matches!(
        resolve_catalog_scope((&state).into(), launcher, &query, false).await,
        Err(ModelHttpError::WorkspaceNotFound)
    ));
    query.workspace = Some("missing".into());
    assert!(matches!(
        resolve_catalog_scope((&state).into(), launcher, &query, true).await,
        Err(ModelHttpError::WorkspaceNotFound)
    ));
}

#[test]
fn launcher_catalog_requires_a_valid_directory_for_global_fallback() {
    let data = tempfile::tempdir().unwrap();
    let file = data.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.desktop_install_bin = Some(data.path().join("bin"));
    let inputs = ModelScopeInputs::from(&state);
    for path in [PathBuf::from("relative"), data.path().join("missing"), file] {
        assert!(matches!(
            launcher_catalog_scope(&inputs, path.to_str().unwrap()),
            Err(ModelScopeError::WorkspaceNotFound)
        ));
    }
    assert!(matches!(
        launcher_catalog_scope(&inputs, data.path().join("..").to_str().unwrap()),
        Err(ModelScopeError::InvalidSelector)
    ));
}

async fn register_workspace(runtime: &mut BuiltinRuntime, data: &Path, directory: &Path) -> String {
    use codeagent_plugin_configuration_and_feature_flags::{
        SettingsPlugin, settings::SettingsPaths,
    };
    use codeagent_plugin_http_server::HttpServerPlugin;
    use codeagent_plugin_storage::{StorageConfig, StoragePlugin};
    use codeagent_plugin_workspace_management::{
        WorkspaceConfig, WorkspacePlugin, WorkspaceService,
    };
    use configuration_and_feature_flags_contracts::services::SettingsProvider;
    use core_runtime_services::http_server::HttpServerService;
    use core_wire::requests::workspace::WorkspaceCreateRequest;
    use storage_contracts::services::StorageService;

    std::fs::create_dir(directory).unwrap();
    runtime
        .mount_service::<_, StorageService>(StoragePlugin, StorageConfig::default())
        .await
        .unwrap();
    runtime
        .mount_service::<_, HttpServerService>(
            HttpServerPlugin::bind("127.0.0.1:0".parse().unwrap()).unwrap(),
            (),
        )
        .await
        .unwrap();
    let user_dir = data.join("settings").join("user");
    std::fs::create_dir_all(&user_dir).unwrap();
    runtime
        .mount_service::<_, SettingsProvider>(
            SettingsPlugin,
            Some(SettingsPaths {
                home_dir: data.join("settings"),
                user_dir,
                additional_dir: None,
            }),
        )
        .await
        .unwrap();
    mount_session_stack(runtime, data).await;
    runtime
        .mount_service::<_, WorkspaceService>(
            WorkspacePlugin,
            WorkspaceConfig {
                database_path: data.join("workspace_management.db"),
                session_directory_source: None,
            },
        )
        .await
        .unwrap();
    let workspaces = runtime.context().get::<WorkspaceService>().unwrap();
    let cwd = directory.to_string_lossy().into_owned();
    workspaces
        .call_async(move |service, _| async move {
            service
                .create_workspace(&WorkspaceCreateRequest {
                    cwd,
                    additional_roots: None,
                    env: None,
                    permission_policy: None,
                    additional_properties: Default::default(),
                })
                .await
        })
        .await
        .unwrap()
        .unwrap()
        .id
}

#[tokio::test]
async fn session_project_follows_cd_but_keeps_the_parent_of_a_temporary_worktree() {
    use crate::model_http::session_location;
    use codeagent_plugin_session_management::codeagent::session_worktree::{
        SessionWorktree,
        config::{WORKTREE_META_KEY, WORKTREE_PLUGIN_NAME},
    };
    use context_management_contracts::session::{
        service::SessionWorktreeService,
        session_meta::{MetaValue, SetSessionMetaParams},
    };
    let data = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let id = SessionId::from("00000000-0000-4000-8000-000000000014");
    assert!(matches!(
        session_location(&runtime.context(), &id).await,
        Err(ModelSelectionError::Unavailable)
    ));
    let session_plugin = mount_session_stack(&mut runtime, data.path()).await;
    create_session(&runtime, data.path()).await;
    let project = data.path().join("next");
    let tree = data.path().join("temporary");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&tree).unwrap();
    let ctx = runtime.context();
    let sessions = ctx.get::<SessionService>().unwrap();
    let cd = |path: &Path| {
        sessions
            .call(|s, _| s.api.change_cwd(&id, path.to_owned()))
            .unwrap()
            .unwrap()
    };
    cd(&project);
    assert_eq!(
        session_location(&ctx, &id)
            .await
            .unwrap()
            .unwrap()
            .cwd
            .as_deref(),
        Some(project.as_path())
    );

    runtime
        .mount_service::<_, SessionWorktreeService>(SessionWorktree, Some(session_plugin))
        .await
        .unwrap();
    cd(&tree);
    let params = SetSessionMetaParams {
        session_id: id.clone(),
        plugin_name: WORKTREE_PLUGIN_NAME.into(),
        name: WORKTREE_META_KEY.into(),
        value: MetaValue::from(serde_json::json!({
            "session_id": id.as_str(), "original_cwd": project, "worktree_path":tree,
            "worktree_name":"temp","worktree_branch":"temp","original_branch":"main",
            "original_head_commit":"abc","hook_based":false
        })),
        operation_id: None,
        expected_revision: None,
        expected_metadata_projection_revision: None,
    };
    ctx.get::<SessionMetaService>()
        .unwrap()
        .call_async(move |s, _| async move { s.api.set_session_meta_detached(params).await })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        session_location(&ctx, &id).await.unwrap().unwrap().cwd,
        Some(project)
    );
}

#[tokio::test]
async fn session_location_preserves_explicit_workspace_after_cd() {
    let data = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    mount_session_stack(&mut runtime, data.path()).await;
    let ctx = runtime.context();
    let sessions = ctx.get::<SessionService>().unwrap();
    let params = CreateSessionParams {
        workspace_id: Some(core_contracts::WorkspaceId::from("ws_123")),
        cwd: Some(data.path().to_owned()),
        ..Default::default()
    };
    let handle = sessions
        .call_async(move |s, _| async move { s.api.create_session(params).await })
        .await
        .unwrap()
        .unwrap();
    let id = handle.context.session_id;
    sessions
        .call(|s, _| s.api.change_cwd(&id, data.path().join("other")))
        .unwrap()
        .unwrap();
    let bound = crate::model_http::session_location(&ctx, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bound.id.unwrap().as_str(), "ws_123");
}

#[tokio::test]
async fn resident_catalog_only_adds_models_from_a_trusted_registered_directory() {
    use crate::model_http::{ModelCatalogQuery, ModelHttpError, resolve_catalog_scope};
    use codeagent_plugin_model_selection::CatalogCaller;

    let data = tempfile::tempdir().unwrap();
    let directory = data.path().join("project");
    let mut runtime = BuiltinRuntime::new();
    let id = register_workspace(&mut runtime, data.path(), &directory).await;
    let store = SqliteStore::open_in_memory().unwrap();
    let mut state = ServerState::with_storage(store.clone());
    state.bind_lifecycle_context(runtime.context());
    let query = ModelCatalogQuery {
        directory: Some(directory.to_string_lossy().into_owned()),
        workspace: None,
        refresh: true,
    };
    let resident = CatalogCaller {
        owner: Some("local-user"),
        launcher: false,
        native_resident: true,
    };
    let resolve = |caller, v2| resolve_catalog_scope((&state).into(), caller, &query, v2);
    let user = Some(ModelRouteScope::new("local-user", None));
    assert_eq!(resolve(resident, true).await.unwrap().scope, user);
    let mut no_dir = query.clone();
    no_dir.directory = None;
    let read = resolve_catalog_scope((&state).into(), resident, &no_dir, true)
        .await
        .unwrap();
    assert!(read.desktop_read);
    assert_eq!(read.scope, user);
    for ordinary in [
        CatalogCaller {
            native_resident: false,
            ..resident
        },
        CatalogCaller {
            owner: Some("other"),
            ..resident
        },
    ] {
        assert!(
            !resolve_catalog_scope((&state).into(), ordinary, &no_dir, true)
                .await
                .unwrap()
                .desktop_read
        );
    }
    let workspaces = runtime.context().get::<WorkspaceService>().unwrap();
    let trusted_id = id.clone();
    workspaces
        .call_async(move |service, _| async move {
            service.set_workspace_trust(&trusted_id, true).await
        })
        .await
        .unwrap()
        .unwrap();
    let read = resolve(resident, true).await.unwrap();
    assert!(read.desktop_read);
    assert_eq!(
        read.scope,
        Some(ModelRouteScope::new("local-user", Some(id.clone())))
    );
    assert!(resolve(resident, false).await.is_err());
    for caller in [
        CatalogCaller {
            native_resident: false,
            ..resident
        },
        CatalogCaller {
            owner: Some("other"),
            ..resident
        },
    ] {
        assert!(resolve(caller, true).await.is_err());
    }
    let mut mismatch = query.clone();
    mismatch.workspace = Some("ws_999".to_string());
    assert!(
        resolve_catalog_scope((&state).into(), resident, &mismatch, true)
            .await
            .is_err()
    );
    let mut traversal = query.clone();
    traversal.directory = Some(directory.join("../project").to_string_lossy().into_owned());
    assert!(
        resolve_catalog_scope((&state).into(), resident, &traversal, true)
            .await
            .is_err()
    );
    let mut unknown = query.clone();
    let child = directory.join("unregistered");
    std::fs::create_dir(&child).unwrap();
    unknown.directory = Some(child.to_string_lossy().into_owned());
    assert_eq!(
        resolve_catalog_scope((&state).into(), resident, &unknown, true)
            .await
            .unwrap()
            .scope,
        user
    );
    store
        .create_workspace(
            "other-child",
            "other",
            child.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    assert!(matches!(
        resolve_catalog_scope((&state).into(), resident, &unknown, true).await,
        Err(ModelHttpError::WorkspaceNotFound)
    ));
    store
        .create_workspace(
            "foreign",
            "other",
            directory.to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    assert!(matches!(
        resolve(resident, true).await,
        Err(ModelHttpError::WorkspaceNotFound)
    ));
}

#[tokio::test]
async fn registered_launcher_directory_resolves_to_global_scope_with_workspace_service() {
    let data = tempfile::tempdir().unwrap();
    let directory = data.path().join("project");
    let mut runtime = BuiltinRuntime::new();
    register_workspace(&mut runtime, data.path(), &directory).await;
    let mut state = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    state.desktop_install_bin = Some(data.path().join("bin"));
    state.bind_lifecycle_context(runtime.context());
    let resolution = launcher_catalog_scope(&(&state).into(), directory.to_str().unwrap()).unwrap();
    assert_eq!(resolution.resolve(&(&state).into()).await.unwrap(), None);
}

#[test]
fn session_scope_preserves_owner_boundary_and_reports_settings_failure() {
    let store = SqliteStore::open_in_memory().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap();
    store
        .create_workspace("workspace", "owner", root, "policy", "now")
        .unwrap();
    store
        .create_session("session", "workspace", "config", "later", "now")
        .unwrap();
    let owner = TurnAdmissionScope::Owner("owner");
    let expected = ModelRouteScope::new("owner", Some("workspace".into()));
    assert_eq!(
        load_session_scope(Some(&store), None, "session", owner).unwrap(),
        Some(expected.clone())
    );

    let loading = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = loading.clone();
    let requested_root = root.to_owned();
    let loader = move |scope: &ModelRouteScope, loaded_root: &str| {
        assert_eq!(scope, &expected);
        assert_eq!(loaded_root, requested_root);
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err(std::io::Error::other("fixture refresh failure"))
    };
    assert!(matches!(
        load_session_scope(
            Some(&store),
            Some(&loader),
            "session",
            TurnAdmissionScope::Owner("other")
        ),
        Err(ModelSelectionError::SessionNotFound)
    ));
    assert_eq!(loading.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(matches!(
        load_session_scope(Some(&store), Some(&loader), "session", owner),
        Err(ModelSelectionError::Unavailable)
    ));
    assert_eq!(loading.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn settings_workspace_resolver_checks_launcher_registrations_and_conflicts() {
    use core_runtime_services::http_server::RequestPrincipal;
    let data = tempfile::tempdir().unwrap();
    let directory = data.path().join("registered");
    let other = data.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let store = SqliteStore::open_in_memory().unwrap();
    // Startup wires settings before the optional Workspace service is mounted.
    let resolve = settings_workspace_resolver(store.clone(), runtime.context()).0;
    let id = register_workspace(&mut runtime, data.path(), &directory).await;
    let context = runtime.context();
    let check = tokio::task::spawn_blocking(move || {
        let launcher = RequestPrincipal::Launcher;
        let device = RequestPrincipal::Device {
            owner_id: "owner".into(),
        };
        let workspace = Some(id.as_str());
        let missing = Err(WorkspaceConfigScopeError::NotFound);
        let root = resolve(&launcher, workspace, None).unwrap();
        assert_eq!(
            root.canonicalize().unwrap(),
            directory.canonicalize().unwrap()
        );
        assert_eq!(resolve(&device, workspace, None), missing);
        assert_eq!(resolve(&device, None, directory.to_str()), missing);
        assert_eq!(resolve(&launcher, Some("ws_999"), None), missing);

        store
            .create_workspace(&id, "owner", other.to_str().unwrap(), "policy", "now")
            .unwrap();
        assert_eq!(resolve(&launcher, workspace, None), missing);
        assert_eq!(resolve(&launcher, workspace, directory.to_str()), missing);
        assert_eq!(resolve(&device, workspace, None).unwrap(), other);

        let same = SqliteStore::open_in_memory().unwrap();
        same.create_workspace(&id, "owner", directory.to_str().unwrap(), "policy", "now")
            .unwrap();
        let resolve = settings_workspace_resolver(same, context).0;
        assert_eq!(resolve(&launcher, workspace, None).unwrap(), root);
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), check)
        .await
        .expect("workspace resolution timed out")
        .unwrap();
}
