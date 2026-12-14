//! 启动方式由宿主在装配开始时发布，业务插件把它声明为可选依赖即可读取。
use super::{LocalService, TrustedStartupPlugins};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use cordis_rs::Service as _;
use core_runtime_services::{LaunchContextService, LaunchMode};

/// 一次性的 CLI 运行发布为非交互式；没有声明的宿主按交互式发布。
#[tokio::test]
async fn the_launch_mode_is_published_for_the_whole_process() {
    let declared = [
        (LaunchMode::NonInteractiveCli, LaunchMode::NonInteractiveCli),
        (LaunchMode::default(), LaunchMode::Interactive),
    ];
    for (declared, expected) in declared {
        let directory = tempfile::tempdir().unwrap();
        let service = LocalService::open_configured(
            directory.path(),
            "127.0.0.1:0".parse().unwrap(),
            "launcher",
            &Profile::default(),
            TrustedStartupPlugins {
                launch: declared,
                ..Default::default()
            },
            async |_: &mut LocalService| Ok(()),
            |_| Ok(()),
        )
        .await
        .unwrap();
        let published = service
            .cordis_context()
            .get::<LaunchContextService>()
            .expect("the launch context is published")
            .call(|service, _| service.mode())
            .unwrap();
        assert_eq!(published, expected);
        let context = service.cordis_context();
        let declarations = context
            .get::<codeagent_plugin_environment_management::EnvironmentRegistry>()
            .unwrap()
            .call(|registry, _| registry.catalog())
            .unwrap()
            .unwrap();
        for (name, component, sensitive) in [
            ("TENCENTCLOUD_SECRET_ID", "web_search_tencent_cloud", true),
            ("TENCENTCLOUD_SECRET_KEY", "web_search_tencent_cloud", true),
            ("TENCENTCLOUD_TIMEOUT_MS", "web_search_tencent_cloud", false),
            (
                "CODEAGENT_DISABLE_BYPASS_PERMISSIONS_MODE",
                "permission",
                false,
            ),
        ] {
            assert!(
                declarations.iter().any(|d| {
                    d.field.name == name
                        && d.owner.contains(&format!("codeagent.env.{component}:"))
                        && d.field.sensitive == sensitive
                        && d.file.ends_with("env_access.rs")
                }),
                "missing native declaration {name} for {component}"
            );
        }
        for excluded in [
            "CODEAGENT_MODEL_TOKEN",
            "CODEAGENT_OTLP_ENDPOINT",
            "CODEAGENT_OTLP_SAMPLE_PERCENT",
            "CODEAGENT_OTLP_BEARER_TOKEN",
            "VOLCANO_API_KEY",
            "CODEAGENT3_CONFIG_DIR",
            "CODEAGENT_CONFIG_HOME",
            "CODEAGENT3_FILE_HISTORY_DB",
            "CODEAGENT3_FILE_HISTORY_DIR",
            "HOME",
            "PATH",
            "CODEAGENT_RELEASE_ROOT",
            "CODEAGENT_CHECKPOINT_SEAL_KEY",
            "CODEAGENT3_LAUNCHER_PID",
            "TOKIO_WORKER_THREADS",
        ] {
            assert!(declarations.iter().all(|d| d.field.name != excluded));
        }
        context
            .get::<codeagent_plugin_environment_management::EnvironmentProvider>()
            .unwrap();
        context
            .get::<codeagent_plugin_environment_management::EnvironmentWriter>()
            .unwrap();
        assert_eq!(
            published.is_interactive(),
            declared == LaunchMode::Interactive
        );
    }
}
