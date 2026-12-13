//! Exercise the native consumer before any full Core service is running.
use codeagent_plugin_updates_and_operations::ReleaseQueryConfig;
use std::{env, process::Command, time::Duration};

#[test]
fn release_settings_keep_product_metadata_and_launcher_overrides() {
    const CHILD: &str = "CODEAGENT_TEST_RELEASE_ENVIRONMENT";
    let executable = env::current_exe().unwrap();
    let root = executable.parent().unwrap();
    if env::var_os(CHILD).is_none() {
        let status = Command::new(&executable)
            .args([
                "--exact",
                "release_settings_keep_product_metadata_and_launcher_overrides",
            ])
            .env(CHILD, "1")
            .env("CODEAGENT3_ENTRYPOINT", "sdk-cli")
            .env("CODEAGENT_UPDATE_CLIENT_TYPE", "fixture-client")
            .env("CODEAGENT_UPDATE_PACKAGE_TYPE", "fixture-package")
            .env("CODEAGENT_RELEASE_ROOT", root)
            .env("CODEAGENT_RELEASE_LAUNCHER", "1")
            .env("CODEAGENT_RELEASE_PUBLIC_KEY", "ab".repeat(32))
            .env("CODEAGENT3_SILENT_UPDATE_INITIAL_DELAY_MS", "23")
            .env("CODEAGENT3_SILENT_UPDATE_INTERVAL_MS", "0")
            .env(
                "ENTERPRISE_ENDPOINT_PACKAGE_CHECK_VERSION_ACCESS",
                "https://example.invalid/access",
            )
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_CHECK_UPDATE")
            .env_remove("ENTERPRISE_ENDPOINT_PACKAGE_QUERY_LATEST")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    let config = codeagent_environment_host::run(|| {
        ReleaseQueryConfig::from_environment(
            "1.2.3",
            Some("abc"),
            Some("build-time"),
            Some("invalid-fallback"),
            true,
        )
    })
    .unwrap()
    .expect("environment consumer must be active before release configuration");
    assert_eq!(config.version, "1.2.3");
    assert_eq!(config.commit_id.as_deref(), Some("abc"));
    assert_eq!(config.build_time.as_deref(), Some("build-time"));
    assert_eq!(config.client_type, "fixture-client");
    assert_eq!(config.package_type, "fixture-package");
    assert!(config.disable_update);
    assert_eq!(config.access_endpoint.unwrap().path(), "/access");
    let online = config.online.unwrap();
    assert_eq!(online.root, root);
    assert_eq!(online.public_key, [0xab; 32]);
    assert!(online.launcher_managed);
    assert_eq!(online.initial_delay, Duration::from_millis(23));
    assert_eq!(online.interval, None);
}
