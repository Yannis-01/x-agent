//! compact-prepare 的挂载条件：等待压缩服务、发布自身服务，以及设置服务不完整时挂载失败。
//!
//! 用例直接经 Cordis 运行时挂载插件，只从服务目录的解析结果与挂载错误观察行为。

use super::*;
use codeagent_plugin_session_management::plugin::codeagent::compact_prepare::CompactPreparePluginError;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, Registration, SettingsError, WorkspaceBinding, WorkspaceHandle,
    WriteFields, WriteResult,
};
use context_management_contracts::session_management::service::compact::CompactPrepareService;
use cordis_plugin_sdk::sdk::PluginError;
use cordis_plugin_sdk::{FiberFailure, LifecycleError};

/// 只挂载会话替身：压缩主流程要求会话服务在场才激活。
async fn mount_session(root: &Context) {
    root.plugin(
        support::FakeSessionPlugin,
        Arc::new(support::FakeSession::new()),
    )
    .await
    .unwrap();
}

/// SDV for 挂载条件：预备插件等待压缩服务发布后才激活，并发布自己的服务。
///
/// # Brief
/// 先挂载会话替身与预备插件（压缩服务尚未发布），断言 `CompactPrepareService` 不可解析；挂载
/// 压缩主流程后，断言 `CompactPrepareService` 可解析。
#[tokio::test]
async fn plugin_activates_once_the_compact_service_is_available() {
    let (_runtime, root) = support::runtime();
    mount_session(&root).await;
    root.plugin(CompactPreparePlugin, ()).await.unwrap();
    assert!(
        root.get::<CompactPrepareService>().is_err(),
        "the service must not be published before the compact service"
    );

    mount_compact(&root).await;

    assert!(root.get::<CompactPrepareService>().is_ok());
}

/// 一律不可用的设置后端：只用来单独发布设置目录或设置服务。
struct UnavailableBackend;

impl SettingsBackend for UnavailableBackend {
    fn register_fields(&self, _registration: Registration) -> Result<(), SettingsError> {
        Err(SettingsError::Unavailable("test backend".to_owned()))
    }

    fn bind_workspace(&self, _binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async { Err(SettingsError::Unavailable("test backend".to_owned())) })
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Box::pin(async { Err(SettingsError::Unavailable("test backend".to_owned())) })
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("test backend".to_owned())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("test backend".to_owned())) })
    }
}

/// 设置目录与设置服务中的一个：两者由同一个插件一起发布，只出现一个是异常装配。
#[derive(Clone, Copy, Debug)]
enum LoneSettingsService {
    Registry,
    Provider,
}

/// 只发布设置目录或设置服务其中一个，模拟两者没有一起发布的异常装配。
async fn mount_lone_settings_service(root: &Context, service: LoneSettingsService) {
    let backend: Arc<dyn SettingsBackend> = Arc::new(UnavailableBackend);
    root.plugin(
        FunctionPlugin::new(
            "test.lone-settings",
            move |run: PluginRunContext, _: Arc<()>| {
                let backend = Arc::clone(&backend);
                async move {
                    match service {
                        LoneSettingsService::Registry => {
                            run.provide(Arc::new(ConfigSchemaRegistry::new(backend)))?;
                        }
                        LoneSettingsService::Provider => {
                            run.provide(Arc::new(SettingsProvider::new(backend)))?;
                        }
                    }
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// 在挂载失败的原因链里找出预备插件自己的错误。
fn activation_cause(failure: &FiberFailure) -> Option<&CompactPreparePluginError> {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(failure.cause.as_ref());
    while let Some(error) = cause {
        if let Some(prepare) = error.downcast_ref::<CompactPreparePluginError>() {
            return Some(prepare);
        }
        cause = error.source();
    }
    None
}

/// SDV for 挂载条件：设置目录与设置服务只存在一个时，预备插件挂载失败。
///
/// # Brief
/// 分别只发布设置目录、只发布设置服务，再挂载压缩主流程与预备插件，断言两次挂载都以
/// `SettingsIncomplete` 失败，且 `CompactPrepareService` 不可解析。
#[tokio::test]
async fn mount_fails_when_the_settings_services_are_incomplete() {
    for service in [LoneSettingsService::Registry, LoneSettingsService::Provider] {
        let (_runtime, root) = support::runtime();
        mount_session(&root).await;
        mount_compact(&root).await;
        mount_lone_settings_service(&root, service).await;

        let error = match root.plugin(CompactPreparePlugin, ()).await {
            Err(error) => error,
            Ok(_) => panic!("{service:?}: mounting must fail with an incomplete settings service"),
        };

        let PluginError::Lifecycle(LifecycleError::ActivationFailed(failure)) = &error else {
            panic!("{service:?}: unexpected mount error: {error:?}");
        };
        assert!(
            matches!(
                activation_cause(failure),
                Some(CompactPreparePluginError::SettingsIncomplete)
            ),
            "{service:?}: unexpected failure cause: {:?}",
            failure.cause
        );
        assert!(
            root.get::<CompactPrepareService>().is_err(),
            "{service:?}: a failed mount must not publish the service"
        );
    }
}
