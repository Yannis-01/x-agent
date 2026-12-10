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
        assert_eq!(
            published.is_interactive(),
            declared == LaunchMode::Interactive
        );
    }
}
