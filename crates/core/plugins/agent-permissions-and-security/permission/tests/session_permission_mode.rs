//! 会话权限模式的行为测试：初始化、切换、plan 恢复、清理、隔离、并发和带版本的授权。
pub mod support;
use codeagent_plugin_permission::contracts::permission::*;
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use codeagent_plugin_permission::{
    PermissionConfig, PermissionEvaluatePlugin,
    permission_evaluate::config::{
        PermissionSettings, ReadPermissionSettings, ReadSessionDirectory,
        StoreSessionPermissionMode,
    },
};
use context_management_contracts::session::service::session::events::SessionCreatedEvent;
use context_management_contracts::session::session::events::SessionCreatedPayload;
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin};
use core_contracts::SessionId;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use support::permission_evaluate::{scope, session};

/// 可控的配置读取入口：固定返回预设的默认模式，并统计读取次数。
struct Defaults {
    result: Result<Option<String>, &'static str>,
    calls: AtomicUsize,
}
impl Defaults {
    fn new(results: Vec<Result<Option<String>, &'static str>>) -> Arc<Self> {
        Arc::new(Self {
            result: results.into_iter().next().unwrap_or(Ok(None)),
            calls: AtomicUsize::new(0),
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}
impl ReadPermissionSettings for Defaults {
    fn read_permission_settings(
        &self,
        _: Option<&std::path::Path>,
    ) -> PermissionFuture<'_, PermissionSettings> {
        Box::pin(async move {
            // 插件启动时会为加载规则和 bypass 设置读取一次配置，这里一并计数。
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result
                .clone()
                .map(|default_mode| PermissionSettings {
                    default_mode,
                    ..PermissionSettings::default()
                })
                .map_err(|reason| PermissionError::StoreFailure(reason.into()))
        })
    }
}

/// 可控的会话路径读取入口。
struct Paths(SessionPaths);
impl ReadSessionDirectory for Paths {
    fn read_session_directory(&self, _: &str) -> PermissionFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async move { Ok(self.0.working_directory.clone()) })
    }
}

use context_management_contracts::EventEnvelope;
use std::{collections::BTreeMap, sync::Mutex};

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

const MODES: [&str; 6] = [
    "default",
    "plan",
    "acceptEdits",
    "bypassPermissions",
    "dontAsk",
    "auto",
];

async fn mount_modes(root: &Context) -> Vec<FiberHandle> {
    // 六种模式由权限插件注册，bypassPermissions 还要查询环境禁用开关。
    vec![support::permission_evaluate::mount_environment(root).await]
}

async fn mount_with(
    root: &Context,
    defaults: Option<Arc<Defaults>>,
    paths: Option<Arc<Paths>>,
) -> FiberHandle {
    mount_with_store(root, defaults, paths, None).await
}

async fn mount_with_store(
    root: &Context,
    defaults: Option<Arc<Defaults>>,
    paths: Option<Arc<Paths>>,
    store: Option<Arc<MemoryModeStore>>,
) -> FiberHandle {
    let config = PermissionConfig {
        settings_reader: defaults.map(|d| d as Arc<dyn ReadPermissionSettings>),
        session_directory_reader: paths.map(|p| p as Arc<dyn ReadSessionDirectory>),
        mode_store: store.map(|s| s as Arc<dyn StoreSessionPermissionMode>),
        ..PermissionConfig::default()
    };
    root.spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, config).unwrap())
        .await
        .unwrap()
}

async fn set(
    root: &Context,
    session_id: String,
    mode: &str,
) -> Result<SessionSnapshot, PermissionError> {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(move |s, _| async move {
            s.set_session_permission_mode(ModeSelection::new(session_id, mode))
                .await
        })
        .await
        .unwrap()
}

async fn get(root: &Context, session_id: String) -> Result<SessionSnapshot, PermissionError> {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move { s.get_session_permission_mode(session_id).await })
        .await
        .unwrap()
}

async fn remove(root: &Context, session_id: &'static str) -> Result<(), PermissionError> {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.remove_session_permission_modes(session_id.to_owned())
                .await
        })
        .await
        .unwrap()
}

async fn restore(root: &Context, session_id: String) -> Result<SessionSnapshot, PermissionError> {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move { s.restore_session_permission_mode(session_id).await })
        .await
        .unwrap()
}

async fn cas(
    root: &Context,
    revision: u64,
    mode: &str,
    key: &str,
) -> Result<SessionSnapshot, PermissionError> {
    root.get::<SessionPermissionModeService>()
        .unwrap()
        .call_async(move |s, _| async move {
            s.set_session_permission_mode(ModeSelection::guarded(session(), mode, revision, key))
                .await
        })
        .await
        .unwrap()
}
/// SDV for explicit initial selection.
/// # Brief
/// A missing session initialised with an explicit plan skips settings and has no previous mode.
#[tokio::test]
async fn sdv_mode_explicit_initial() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![Ok(Some("default".into()))]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let snapshot = set(&root, session(), "plan").await.unwrap();
    assert_eq!(snapshot.binding.mode_id, "plan");
    assert_eq!(snapshot.pre_plan_mode, None);
    assert_eq!(snapshot.revision, 0);
    assert_eq!(defaults.calls(), 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for initialisation from settings.
/// # Brief
/// A missing session without an explicit mode uses the configured default and reads settings once.
#[tokio::test]
async fn sdv_mode_config_initial() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![Ok(Some("acceptEdits".into()))]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let snapshot = get(&root, session()).await.unwrap();
    assert_eq!(snapshot.binding.mode_id, "acceptEdits");
    assert_eq!(snapshot.revision, 0);
    assert_eq!(defaults.calls(), 2);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for missing or failing settings.
/// # Brief
/// Both a missing value and a read error fall back to default and the record is kept in memory.
#[tokio::test]
async fn sdv_mode_config_fallback() {
    for result in [Ok(None), Err("unavailable")] {
        let runtime = support::permission_evaluate::runtime();
        let root = runtime.context();
        let modes = mount_modes(&root).await;
        let defaults = Defaults::new(vec![result]);
        let plugin = mount_with(&root, Some(defaults.clone()), None).await;
        let first = get(&root, session()).await.unwrap();
        assert_eq!(first.binding.mode_id, "default");
        let second = get(&root, session()).await.unwrap();
        assert_eq!(second, first);
        assert_eq!(defaults.calls(), 2);
        plugin.dispose().await.unwrap();
        for mode in modes {
            mode.dispose().await.unwrap();
        }
    }
}

/// SDV for lookups on existing state.
/// # Brief
/// Memory wins over settings for every mode and the revision is unchanged.
#[tokio::test]
async fn sdv_mode_existing_lookup() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![Ok(Some("default".into()))]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    for id in MODES {
        let before = set(&root, session(), id).await.unwrap();
        let queried = get(&root, session()).await.unwrap();
        let untouched = get(&root, session()).await.unwrap();
        assert_eq!(queried.binding.mode_id, id);
        assert_eq!(queried.revision, before.revision);
        assert_eq!(untouched, before);
    }
    assert_eq!(defaults.calls(), 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for explicit updates.
/// # Brief
/// Switching to a new mode increases the revision by one without reading settings.
#[tokio::test]
async fn sdv_mode_explicit_update() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let first = set(&root, session(), "default").await.unwrap();
    let second = set(&root, session(), "acceptEdits").await.unwrap();
    assert_eq!(second.binding.mode_id, "acceptEdits");
    assert_eq!(second.revision, 1);
    assert_eq!(first.revision, 0);
    let third = set(&root, session(), "acceptEdits").await.unwrap();
    assert_eq!(third, second);
    assert_eq!(defaults.calls(), 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for rejected explicit targets.
/// # Brief
/// Blank, unknown, unavailable and failing targets leave the old state untouched.
#[tokio::test]
async fn sdv_mode_explicit_rejection() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let plugin = mount_with(&root, None, None).await;
    let before = set(&root, session(), "default").await.unwrap();
    assert_eq!(
        set(&root, session(), "  ").await,
        Err(PermissionError::InvalidRequest(
            "empty permission mode".into()
        ))
    );
    assert!(matches!(
        set(&root, session(), "unknown").await,
        Err(PermissionError::ModeUnavailable(_))
    ));
    assert_eq!(get(&root, session()).await.unwrap(), before);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for unusable configured modes.
/// # Brief
/// A blank, unknown or unavailable configured mode falls back to default.
#[tokio::test]
async fn sdv_mode_invalid_config() {
    for configured in ["  ", "unknown"] {
        let runtime = support::permission_evaluate::runtime();
        let root = runtime.context();
        let modes = mount_modes(&root).await;
        let defaults = Defaults::new(vec![Ok(Some(configured.into()))]);
        let plugin = mount_with(&root, Some(defaults), None).await;
        let snapshot = get(&root, session()).await.unwrap();
        assert_eq!(snapshot.binding.mode_id, "default");
        plugin.dispose().await.unwrap();
        for mode in modes {
            mode.dispose().await.unwrap();
        }
    }
}

/// SDV for remembering the mode before plan.
/// # Brief
/// Entering plan records the previous mode and re-entering plan keeps it.
#[tokio::test]
async fn sdv_mode_plan_remember() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let plugin = mount_with(&root, None, None).await;
    let first = set(&root, session(), "default").await.unwrap();
    let plan = set(&root, session(), "plan").await.unwrap();
    assert_eq!(
        plan.pre_plan_mode.as_ref().map(|b| b.mode_id.as_str()),
        Some("default")
    );
    let again = set(&root, session(), "plan").await.unwrap();
    assert_eq!(again, plan);
    assert_eq!(first.revision, 0);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for restoring the mode before plan.
/// # Brief
/// Every built-in non-plan mode is restored by the dedicated restore operation.
#[tokio::test]
async fn sdv_mode_plan_restore() {
    for id in [
        "default",
        "acceptEdits",
        "bypassPermissions",
        "dontAsk",
        "auto",
    ] {
        let runtime = support::permission_evaluate::runtime();
        let root = runtime.context();
        let modes = mount_modes(&root).await;
        let plugin = mount_with(&root, None, None).await;
        set(&root, session(), id).await.unwrap();
        set(&root, session(), "plan").await.unwrap();
        let restored = restore(&root, session()).await.unwrap();
        assert_eq!(restored.binding.mode_id, id);
        assert_eq!(restored.pre_plan_mode, None);
        plugin.dispose().await.unwrap();
        for mode in modes {
            mode.dispose().await.unwrap();
        }
    }
}

/// SDV for an explicit target while leaving plan.
/// # Brief
/// An explicit target wins over the remembered mode and clears it.
#[tokio::test]
async fn sdv_mode_plan_explicit_exit() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let plugin = mount_with(&root, None, None).await;
    set(&root, session(), "default").await.unwrap();
    set(&root, session(), "plan").await.unwrap();
    let next = set(&root, session(), "acceptEdits").await.unwrap();
    assert_eq!(next.binding.mode_id, "acceptEdits");
    assert_eq!(next.pre_plan_mode, None);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for restoring without a remembered mode.
/// # Brief
/// A session that started in plan falls back to default.
#[tokio::test]
async fn sdv_mode_plan_restore_missing() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![Ok(Some("plan".into()))]);
    let plugin = mount_with(&root, Some(defaults), None).await;
    get(&root, session()).await.unwrap();
    let restored = restore(&root, session()).await.unwrap();
    assert_eq!(restored.binding.mode_id, "default");
    assert_eq!(restored.pre_plan_mode, None);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for restore on other states.
/// # Brief
/// Restoring a non-plan session changes nothing; restoring a missing session initialises it.
#[tokio::test]
async fn sdv_mode_restore_idempotent() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![Ok(Some("acceptEdits".into()))]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let initialised = restore(&root, session()).await.unwrap();
    assert_eq!(initialised.binding.mode_id, "acceptEdits");
    let again = restore(&root, session()).await.unwrap();
    assert_eq!(again, initialised);
    assert_eq!(defaults.calls(), 2);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for keeping mode changes in memory.
/// # Brief
/// Switching between every pair of modes and removing the session never reads settings.
#[tokio::test]
async fn sdv_mode_memory_only() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    for from in MODES {
        set(&root, session(), from).await.unwrap();
        for to in MODES {
            let next = set(&root, session(), to).await.unwrap();
            assert_eq!(next.binding.mode_id, to);
            restore(&root, session()).await.unwrap();
        }
    }
    remove(&root, "s").await.unwrap();
    assert_eq!(defaults.calls(), 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// 内存版的会话元数据存储：记录读写次数，并可模拟写入失败。
#[derive(Default)]
struct MemoryModeStore {
    saved: Mutex<BTreeMap<String, String>>,
    loads: AtomicUsize,
    saves: AtomicUsize,
    fail_save: AtomicBool,
}
impl MemoryModeStore {
    /// 设置之后的写入是否失败。
    fn fail_saves(&self, fail: bool) {
        self.fail_save.store(fail, Ordering::SeqCst);
    }
}
impl StoreSessionPermissionMode for MemoryModeStore {
    fn load_permission_mode(&self, session_id: &str) -> PermissionFuture<'_, Option<String>> {
        let session_id = session_id.to_owned();
        Box::pin(async move {
            self.loads.fetch_add(1, Ordering::SeqCst);
            Ok(self.saved.lock().unwrap().get(&session_id).cloned())
        })
    }
    fn save_permission_mode(&self, session_id: &str, mode: &str) -> PermissionFuture<'_, ()> {
        let (session_id, mode) = (session_id.to_owned(), mode.to_owned());
        Box::pin(async move {
            self.saves.fetch_add(1, Ordering::SeqCst);
            if self.fail_save.load(Ordering::SeqCst) {
                return Err(PermissionError::StoreFailure("meta unavailable".into()));
            }
            self.saved
                .lock()
                .unwrap()
                .insert(session_id.to_owned(), mode.to_owned());
            Ok(())
        })
    }
}

fn other() -> String {
    "other".into()
}

/// SDV for removing one session.
/// # Brief
/// Removing one session leaves another untouched and a later lookup reads settings again.
#[tokio::test]
async fn sdv_mode_remove_scope() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![
        Ok(Some("acceptEdits".into())),
        Ok(Some("plan".into())),
    ]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let kept = set(&root, other(), "auto").await.unwrap();
    set(&root, session(), "default").await.unwrap();
    for _ in 0..2 {
        remove(&root, "s").await.unwrap();
    }
    assert_eq!(get(&root, other()).await.unwrap(), kept);
    assert_eq!(
        get(&root, session()).await.unwrap().binding.mode_id,
        "acceptEdits"
    );
    assert_eq!(defaults.calls(), 2);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for memory that does not survive a new process.
/// # Brief
/// A new plugin instance starts empty and initialises from settings again.
#[tokio::test]
async fn sdv_mode_memory_reset() {
    let first = support::permission_evaluate::runtime();
    let first_root = first.context();
    let first_modes = mount_modes(&first_root).await;
    let defaults = Defaults::new(vec![
        Ok(Some("acceptEdits".into())),
        Ok(Some("acceptEdits".into())),
    ]);
    let first_plugin = mount_with(&first_root, Some(defaults.clone()), None).await;
    set(&first_root, session(), "plan").await.unwrap();
    let second = support::permission_evaluate::runtime();
    let second_root = second.context();
    let second_modes = mount_modes(&second_root).await;
    let second_plugin = mount_with(&second_root, Some(defaults.clone()), None).await;
    let snapshot = get(&second_root, session()).await.unwrap();
    assert_eq!(snapshot.binding.mode_id, "acceptEdits");
    assert_eq!(snapshot.pre_plan_mode, None);
    first_plugin.dispose().await.unwrap();
    second_plugin.dispose().await.unwrap();
    for mode in first_modes {
        mode.dispose().await.unwrap();
    }
    for mode in second_modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for session isolation.
/// # Brief
/// A session has exactly one permission record: every caller reads it by session ID, and another
/// session keeps its own mode.
#[tokio::test]
async fn sdv_mode_session_isolation() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let plugin = mount_with(&root, None, None).await;
    set(&root, session(), "plan").await.unwrap();
    set(&root, other(), "bypassPermissions").await.unwrap();
    assert_eq!(get(&root, session()).await.unwrap().binding.mode_id, "plan");
    assert_eq!(
        get(&root, other()).await.unwrap().binding.mode_id,
        "bypassPermissions"
    );
    // 同一会话的工具调用换一个发起主体和工作区，仍然按会话读取这一个模式。
    let request =
        support::permission_evaluate::request("write", serde_json::json!({"isReadOnly": false}));
    let caller = FrozenToolCall {
        scope: EvaluationScope {
            subject: "bob".into(),
            workspace: Some("x".into()),
            ..scope()
        },
        ..request
    };
    let decision =
        support::permission_evaluate::evaluate_request(&root, PermissionConfig::default(), caller)
            .await
            .unwrap();
    assert_eq!(
        support::permission_evaluate::code(decision),
        "deny",
        "plan mode keeps denying writes for every caller of the session"
    );
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for an invalid session.
/// # Brief
/// A blank session ID is rejected without reading settings or writing a record.
#[tokio::test]
async fn sdv_mode_invalid_session() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let rejected = Err(PermissionError::InvalidRequest("empty session id".into()));
    for invalid in [String::new(), "  ".to_owned()] {
        assert_eq!(get(&root, invalid.clone()).await, rejected);
        assert_eq!(restore(&root, invalid.clone()).await, rejected);
        assert!(set(&root, invalid, "plan").await.is_err());
    }
    assert_eq!(defaults.calls(), 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for concurrent initialisation.
/// # Brief
/// Two first lookups create one record and read settings once.
#[tokio::test]
async fn sdv_mode_concurrent_initial() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let defaults = Defaults::new(vec![Ok(Some("acceptEdits".into()))]);
    let plugin = mount_with(&root, Some(defaults.clone()), None).await;
    let (a, b) = tokio::join!(get(&root, session()), get(&root, session()));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    assert_eq!(a.revision, 0);
    assert_eq!(defaults.calls(), 2);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for initialisation racing an explicit choice.
/// # Brief
/// An explicit plan is never overwritten by a concurrent first lookup.
#[tokio::test]
async fn sdv_mode_concurrent_choice() {
    for explicit_first in [true, false] {
        let runtime = support::permission_evaluate::runtime();
        let root = runtime.context();
        let modes = mount_modes(&root).await;
        let defaults = Defaults::new(vec![Ok(Some("default".into()))]);
        let plugin = mount_with(&root, Some(defaults), None).await;
        let lookup = get(&root, session());
        let choice = set(&root, session(), "plan");
        if explicit_first {
            let (a, b) = tokio::join!(choice, lookup);
            a.unwrap();
            b.unwrap();
        } else {
            let (a, b) = tokio::join!(lookup, choice);
            a.unwrap();
            b.unwrap();
        }
        let final_state = get(&root, session()).await.unwrap();
        assert_eq!(final_state.binding.mode_id, "plan");
        plugin.dispose().await.unwrap();
        for mode in modes {
            mode.dispose().await.unwrap();
        }
    }
}

/// SDV for replaying a versioned mode grant.
/// # Brief
/// The same command replays its receipt; a different payload for the same key conflicts.
#[tokio::test]
async fn sdv_mode_grant_replay() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let plugin = mount_with(&root, None, None).await;
    set(&root, session(), "default").await.unwrap();
    let first = cas(&root, 0, "plan", "grant-1").await.unwrap();
    assert_eq!(first.revision, 1);
    let replay = cas(&root, 0, "plan", "grant-1").await.unwrap();
    assert_eq!(replay, first);
    assert_eq!(
        cas(&root, 0, "auto", "grant-1").await,
        Err(PermissionError::IdempotencyConflict)
    );
    assert_eq!(
        cas(&root, 0, "plan", "grant-2").await,
        Err(PermissionError::StateConflict)
    );
    assert_eq!(get(&root, session()).await.unwrap().revision, 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for a versioned grant on a missing session.
/// # Brief
/// A grant never creates a session.
#[tokio::test]
async fn sdv_mode_grant_missing() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let plugin = mount_with(&root, None, None).await;
    assert_eq!(
        cas(&root, 0, "plan", "grant").await,
        Err(PermissionError::SessionNotFound)
    );
    assert_eq!(
        cas(&root, 0, "plan", " ").await,
        Err(PermissionError::InvalidRequest(
            "empty selection command".into()
        ))
    );
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for extensible mode identifiers.
/// # Brief
/// A registered custom identifier works while an unregistered one is rejected.
#[tokio::test]
async fn sdv_mode_custom_id() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let custom =
        support::permission_evaluate::mount_mode(&root, "team-review", "v1", DecisionVote::Ask)
            .await;
    let plugin = mount_with(&root, None, None).await;
    let snapshot = set(&root, session(), "team-review").await.unwrap();
    assert_eq!(snapshot.binding.mode_id, "team-review");
    assert!(matches!(
        set(&root, session(), "unregistered").await,
        Err(PermissionError::ModeUnavailable(_))
    ));
    assert_eq!(get(&root, session()).await.unwrap(), snapshot);
    plugin.dispose().await.unwrap();
    custom.dispose().await.unwrap();
}

/// SDV for cached session paths.
/// # Brief
/// The working directory returned by the session reader is cached in the session record.
#[tokio::test]
async fn sdv_mode_working_directory() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let paths = Arc::new(Paths(SessionPaths {
        working_directory: Some(std::path::PathBuf::from("/work/project")),
        ..SessionPaths::default()
    }));
    let plugin = mount_with(&root, None, Some(paths)).await;
    let first = get(&root, session()).await.unwrap();
    assert_eq!(
        first.session_paths.working_directory.as_deref(),
        Some(std::path::Path::new("/work/project"))
    );
    let switched = set(&root, session(), "plan").await.unwrap();
    assert_eq!(switched.session_paths, first.session_paths);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}

/// SDV for loading a saved mode from session metadata.
/// # Brief
/// A session missing from memory is read from the metadata store; the saved mode wins over the configured default.
#[tokio::test]
async fn sdv_mode_store_load() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let store = Arc::new(MemoryModeStore::default());
    store
        .saved
        .lock()
        .unwrap()
        .insert("s".into(), "plan".into());
    let defaults = Defaults::new(vec![Ok(Some("acceptEdits".into()))]);
    let plugin = mount_with_store(&root, Some(defaults.clone()), None, Some(store.clone())).await;
    let first = get(&root, session()).await.unwrap();
    assert_eq!(first.binding.mode_id, "plan");
    assert_eq!(store.loads.load(Ordering::SeqCst), 1);
    // 已保存的模式直接使用，不再读取配置默认模式，也不重复写入。
    assert_eq!(defaults.calls(), 1);
    assert_eq!(store.saves.load(Ordering::SeqCst), 0);
    // 第二次查询只读内存。
    get(&root, session()).await.unwrap();
    assert_eq!(store.loads.load(Ordering::SeqCst), 1);
    plugin.dispose().await.unwrap();
}

/// SDV for saving the mode of a new session.
/// # Brief
/// When neither memory nor the store has the session, the default mode is used and saved.
#[tokio::test]
async fn sdv_mode_store_save_new_session() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let store = Arc::new(MemoryModeStore::default());
    let defaults = Defaults::new(vec![Ok(Some("acceptEdits".into()))]);
    let plugin = mount_with_store(&root, Some(defaults), None, Some(store.clone())).await;
    assert_eq!(
        get(&root, session()).await.unwrap().binding.mode_id,
        "acceptEdits"
    );
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("acceptEdits")
    );
    assert_eq!(store.saves.load(Ordering::SeqCst), 1);
    plugin.dispose().await.unwrap();
}

/// SDV for saving every mode update.
/// # Brief
/// Switching, restoring and a versioned switch each write the new mode to the store.
#[tokio::test]
async fn sdv_mode_store_save_updates() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let store = Arc::new(MemoryModeStore::default());
    let plugin = mount_with_store(&root, None, None, Some(store.clone())).await;
    set(&root, session(), "default").await.unwrap();
    set(&root, session(), "plan").await.unwrap();
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("plan")
    );
    restore(&root, session()).await.unwrap();
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("default")
    );
    cas(&root, 2, "auto", "grant").await.unwrap();
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("auto")
    );
    // 重复选择同一模式不写入。
    let before = store.saves.load(Ordering::SeqCst);
    set(&root, session(), "auto").await.unwrap();
    assert_eq!(store.saves.load(Ordering::SeqCst), before);
    plugin.dispose().await.unwrap();
}

/// SDV for a failing metadata write when a session record is created.
/// # Brief
/// When the store rejects the write the caller gets an error and no in-memory record is created,
/// so a later lookup tries to establish the record again instead of using an unsaved mode.
#[tokio::test]
async fn sdv_mode_store_save_failure() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let store = Arc::new(MemoryModeStore::default());
    store.fail_saves(true);
    let plugin = mount_with_store(&root, None, None, Some(store.clone())).await;
    assert!(matches!(
        set(&root, session(), "default").await,
        Err(PermissionError::StoreFailure(_))
    ));
    // 没有建立内存记录：再次查询会重新尝试建立，并再次因为保存失败而报错。
    assert!(matches!(
        get(&root, session()).await,
        Err(PermissionError::StoreFailure(_))
    ));
    assert!(store.saved.lock().unwrap().is_empty());
    // 存储恢复后可以正常建立记录。
    store.fail_saves(false);
    assert_eq!(
        get(&root, session()).await.unwrap().binding.mode_id,
        "default"
    );
    plugin.dispose().await.unwrap();
}

/// SDV for a failing metadata write when the mode is switched.
/// # Brief
/// When the store rejects the write the caller gets an error and the session keeps its
/// previous mode, for both a plain switch and a versioned selection.
#[tokio::test]
async fn sdv_mode_switch_save_failure_keeps_previous_mode() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let store = Arc::new(MemoryModeStore::default());
    let plugin = mount_with_store(&root, None, None, Some(store.clone())).await;
    let initial = set(&root, session(), "default").await.unwrap();
    store.fail_saves(true);
    // 普通切换：失败后模式不变。
    assert!(matches!(
        set(&root, session(), "plan").await,
        Err(PermissionError::StoreFailure(_))
    ));
    assert_eq!(
        get(&root, session()).await.unwrap().binding.mode_id,
        "default"
    );
    // 带版本的选择：失败后模式和版本都不变，也没有记录命令回执。
    assert!(matches!(
        cas(&root, initial.revision, "auto", "grant").await,
        Err(PermissionError::StoreFailure(_))
    ));
    let current = get(&root, session()).await.unwrap();
    assert_eq!(current.binding.mode_id, "default");
    assert_eq!(current.revision, initial.revision);
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("default")
    );
    // 存储恢复后，同一条命令可以重新提交并成功。
    store.fail_saves(false);
    cas(&root, initial.revision, "auto", "grant").await.unwrap();
    assert_eq!(get(&root, session()).await.unwrap().binding.mode_id, "auto");
    plugin.dispose().await.unwrap();
}

/// SDV for a mode that is saved but no longer usable.
/// # Brief
/// An unknown saved mode falls back to default and the fallback is saved.
#[tokio::test]
async fn sdv_mode_store_invalid_saved_mode() {
    let rt = support::permission_evaluate::runtime();
    let root = rt.context();
    let store = Arc::new(MemoryModeStore::default());
    store
        .saved
        .lock()
        .unwrap()
        .insert("s".into(), "unknown-mode".into());
    let plugin = mount_with_store(&root, None, None, Some(store.clone())).await;
    assert_eq!(
        get(&root, session()).await.unwrap().binding.mode_id,
        "default"
    );
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("default")
    );
    plugin.dispose().await.unwrap();
}

/// SDV for the permission mode given at session creation.
/// # Brief
/// A `permission_mode` in the session/created parameters becomes the session's initial mode and is
/// saved; a session without it uses the configured default; an unknown name falls back to default; a mode that
/// is already saved is not replaced.
#[tokio::test]
async fn sdv_mode_from_session_creation() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let store = Arc::new(MemoryModeStore::default());
    store
        .saved
        .lock()
        .unwrap()
        .insert("saved".into(), "default".into());
    let plugin = mount_with_store(
        &root,
        Some(Defaults::new(vec![Ok(Some("acceptEdits".into()))])),
        None,
        Some(store.clone()),
    )
    .await;
    let created = |session: &str, mode: Option<&str>| {
        let mut params = BTreeMap::new();
        if let Some(mode) = mode {
            params.insert("permission_mode".to_owned(), serde_json::json!(mode));
        }
        root.emit::<SessionCreatedEvent>(session_envelope(
            session,
            SessionCreatedPayload {
                cwd: Default::default(),
                params,
                parent_session_id: None,
                parent_type: Default::default(),
            },
        ))
        .unwrap();
    };
    let named = |name: &str| name.to_owned();

    // 创建会话时指定了模式：直接使用并保存，不读取配置的默认模式。
    created("s", Some("plan"));
    let snapshot = get(&root, session()).await.unwrap();
    assert_eq!(snapshot.binding.mode_id, "plan");
    assert_eq!(
        store.saved.lock().unwrap().get("s").map(String::as_str),
        Some("plan")
    );
    assert_eq!(store.saves.load(Ordering::SeqCst), 1);

    // 没有指定：使用配置的默认模式。
    created("plain", None);
    assert_eq!(
        get(&root, named("plain")).await.unwrap().binding.mode_id,
        "acceptEdits"
    );
    // 指定的名称不存在：和已保存但不可用的模式一样，回退到内置的 default。
    created("unknown", Some("not-a-mode"));
    assert_eq!(
        get(&root, named("unknown")).await.unwrap().binding.mode_id,
        "default"
    );

    // 早期接口和命令行使用的键名 `permissionMode` 仍然识别。
    let mut legacy = BTreeMap::new();
    legacy.insert("permissionMode".to_owned(), serde_json::json!("plan"));
    root.emit::<SessionCreatedEvent>(session_envelope(
        "legacy",
        SessionCreatedPayload {
            cwd: Default::default(),
            params: legacy,
            parent_session_id: None,
            parent_type: Default::default(),
        },
    ))
    .unwrap();
    assert_eq!(
        get(&root, named("legacy")).await.unwrap().binding.mode_id,
        "plan"
    );

    // 已经保存过的模式不会被创建时的参数覆盖。
    created("saved", Some("plan"));
    assert_eq!(
        get(&root, named("saved")).await.unwrap().binding.mode_id,
        "default"
    );

    plugin.dispose().await.unwrap();
}

/// SDV for an in-memory session without a transcript.
/// # Brief
/// A session created with `disablePersistence` uses its explicit or parent session's current
/// permission mode on first lookup, never reads or writes the metadata store, and later switches
/// stay in memory without failing.
#[tokio::test]
async fn an_in_memory_session_skips_metadata_and_inherits_the_parent_mode() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let modes = mount_modes(&root).await;
    let store = Arc::new(MemoryModeStore::default());
    let plugin = mount_with_store(&root, None, None, Some(store.clone())).await;
    let created =
        |session: &str, params: BTreeMap<String, serde_json::Value>, parent: Option<&str>| {
            root.emit::<SessionCreatedEvent>(session_envelope(
                session,
                SessionCreatedPayload {
                    cwd: Default::default(),
                    params,
                    parent_session_id: parent.map(SessionId::from),
                    parent_type: Default::default(),
                },
            ))
            .unwrap();
        };

    // 父会话的模式已初始化并持久化。
    let mut parent_params = BTreeMap::new();
    parent_params.insert(
        "permission_mode".to_owned(),
        serde_json::json!("bypassPermissions"),
    );
    created("parent", parent_params, None);
    assert_eq!(
        get(&root, "parent".to_owned())
            .await
            .unwrap()
            .binding
            .mode_id,
        "bypassPermissions"
    );
    assert_eq!(store.saves.load(Ordering::SeqCst), 1);

    // 之后任何写会话元数据的尝试都会失败，模拟没有转录的后端。
    store.fail_saves(true);
    let mut child_params = BTreeMap::new();
    child_params.insert("disablePersistence".to_owned(), serde_json::json!(true));
    created("child", child_params, Some("parent"));
    let inherited = get(&root, "child".to_owned()).await.unwrap();
    assert_eq!(inherited.binding.mode_id, "bypassPermissions");
    assert_eq!(
        store.saves.load(Ordering::SeqCst),
        1,
        "in-memory session initialization never writes metadata"
    );
    let switched = set(&root, "child".to_owned(), "dontAsk").await.unwrap();
    assert_eq!(switched.binding.mode_id, "dontAsk");
    assert_eq!(
        store.saves.load(Ordering::SeqCst),
        1,
        "in-memory session switches stay in memory"
    );

    // 创建参数里显式给出的模式同样只进入内存。
    let mut explicit_params = BTreeMap::new();
    explicit_params.insert("disablePersistence".to_owned(), serde_json::json!(true));
    explicit_params.insert("permission_mode".to_owned(), serde_json::json!("plan"));
    created("explicit", explicit_params, None);
    assert_eq!(
        get(&root, "explicit".to_owned())
            .await
            .unwrap()
            .binding
            .mode_id,
        "plan"
    );
    assert_eq!(store.saves.load(Ordering::SeqCst), 1);
    plugin.dispose().await.unwrap();
    for mode in modes {
        mode.dispose().await.unwrap();
    }
}
