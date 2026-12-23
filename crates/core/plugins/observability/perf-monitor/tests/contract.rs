//! 契约测试：插件身份、路由声明与配置默认值是稳定的普通值。

use codeagent_plugin_perf_monitor::{DESCRIPTOR, HTTP_ROUTES, PLUGIN_ID, PerfConfig};
use std::time::Duration;

/// SDV for the stable plugin identity
/// # Brief
/// Read the descriptor and compare the domain, the plugin id and the crate name.
#[test]
fn sdv_plugin_identity_is_stable() {
    assert_eq!("perf_monitor", PLUGIN_ID);
    assert_eq!("observability", DESCRIPTOR.domain);
    assert_eq!(Some("codeagent_plugin_perf_monitor"), DESCRIPTOR.crate_name);
    assert_eq!(
        "crates/core/plugins/observability/perf-monitor",
        DESCRIPTOR.directory
    );
    assert!(DESCRIPTOR.delivered);
}

/// SDV for the declared routes
/// # Brief
/// Read the fallback declarations and compare the five v2 paths, methods and message.
#[test]
fn sdv_http_routes_declare_five_v2_paths() {
    use agent_plugin_http::Method;
    assert_eq!(5, HTTP_ROUTES.len());
    let expected = [
        (Method::GET, "/api/v2/perf/status"),
        (Method::POST, "/api/v2/perf/enable"),
        (Method::POST, "/api/v2/perf/disable"),
        (Method::GET, "/api/v2/perf/timeline"),
        (Method::GET, "/api/v2/perf/hotspots"),
    ];
    for (route, (method, path)) in HTTP_ROUTES.iter().zip(expected) {
        assert_eq!(method, route.method, "{path}");
        assert_eq!(path, route.path, "{path}");
        assert_eq!(PLUGIN_ID, route.plugin_id, "{path}");
        assert_eq!("perf monitor is not mounted", route.unavailable_message);
    }
}

/// SDV for the design defaults
/// # Brief
/// Read the default configuration and compare with the legacy values.
#[test]
fn sdv_default_config_matches_legacy_defaults() {
    let config = PerfConfig::default();
    assert!(!config.enabled);
    assert_eq!(Duration::from_millis(1000), config.sample_interval);
    assert_eq!(20 * 1024 * 1024, config.max_file_bytes);
    assert_eq!(1000, config.max_ring_events);
    assert!(config.log_path.is_none());
}

/// SDV for the factory ownership check
/// # Brief
/// A component from another crate is rejected before any mount work.
#[tokio::test]
async fn sdv_factory_rejects_foreign_components() {
    struct Foreign;
    impl cordis_plugin_sdk::Plugin for Foreign {
        type Config = ();
        type Input = ();
        type PrepareError = std::convert::Infallible;
        type ApplyError = cordis_plugin_sdk::ResourceError;
        fn name(&self) -> &str {
            "test.foreign"
        }
        fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
            Ok(config)
        }
        async fn apply(
            &self,
            _context: cordis_plugin_sdk::PluginRunContext,
            _config: &Self::Input,
        ) -> Result<(), Self::ApplyError> {
            Ok(())
        }
    }
    let runtime = cordis_plugin_sdk::Runtime::new(tokio::runtime::Handle::current());
    let outcome = codeagent_plugin_perf_monitor::Factory
        .activate(&runtime.context(), Foreign, ())
        .await;
    let error = match outcome {
        Err(error) => error,
        Ok(_activation) => panic!("a foreign component is rejected"),
    };
    assert_eq!(std::io::ErrorKind::InvalidInput, error.kind());
    assert_eq!(
        "component belongs to another logical plugin",
        error.to_string()
    );
}
