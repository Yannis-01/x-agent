use installer_core::payload::{sha256_file, PayloadEntry, PayloadManifest};
use installer_core::{InstallerEngine, PluginManager};
use installer_plugin_api::{
    ComponentSpec, InstallOptions, InstallProgressEvent, InstallScope, InstalledReceipt,
    InstallerPlugin, PluginContext, ProgressSink, Result,
};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

struct MemoryProgressSink {
    events: Mutex<Vec<InstallProgressEvent>>,
}

impl MemoryProgressSink {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
        }
    }

    fn snapshot(&self) -> Vec<InstallProgressEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl ProgressSink for MemoryProgressSink {
    fn emit(&self, event: InstallProgressEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn create_zip(dest: &Path, entries: &[(&str, &[u8])]) {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let file = File::create(dest).unwrap();
    let mut zw = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (name, data) in entries {
        zw.start_file(*name, opts).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap();
}

fn build_fixture_payload(payload_dir: &Path) {
    let core_zip = payload_dir.join("core.zip");
    create_zip(
        &core_zip,
        &[
            ("bin/codeagent.exe", b"stub-core"),
            ("bin/tui/codeagent-tui.exe", b"stub-tui"),
            ("config/default.yaml", b"mode: local\n"),
        ],
    );
    let ext_zip = payload_dir.join("components/sample_ext.zip");
    create_zip(&ext_zip, &[("driver.txt", b"sample-extension")]);

    let (core_sha, core_sz) = sha256_file(&core_zip).unwrap();
    let (ext_sha, ext_sz) = sha256_file(&ext_zip).unwrap();

    let manifest = PayloadManifest {
        version: "2.4.0".to_string(),
        entries: vec![
            PayloadEntry {
                id: "core".to_string(),
                rel_path: "core.zip".to_string(),
                sha256: core_sha,
                size_bytes: core_sz,
                unpacked_bytes: 0,
            },
            PayloadEntry {
                id: "sample_ext".to_string(),
                rel_path: "components/sample_ext.zip".to_string(),
                sha256: ext_sha,
                size_bytes: ext_sz,
                unpacked_bytes: 0,
            },
        ],
    };
    fs::write(
        payload_dir.join("payload-manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    fs::create_dir_all(payload_dir.join("plugins")).unwrap();
    let ext_manifest = serde_json::json!({
        "id": "test.sample_ext",
        "display_name": "Sample Extension",
        "api_version": 1,
        "components": [
            {
                "id": "sample_ext",
                "name_zh": "示例扩展",
                "name_en": "Sample Extension",
                "desc_zh": "测试用外部扩展",
                "desc_en": "Test external extension",
                "size_mb": 1.0,
                "required": false,
                "default_selected": true,
                "payload_zip": "components/sample_ext.zip",
                "target_subdir": "extensions/sample_ext"
            }
        ]
    });
    fs::write(
        payload_dir.join("plugins/sample-ext.plugin.json"),
        serde_json::to_vec_pretty(&ext_manifest).unwrap(),
    )
    .unwrap();
}

#[test]
fn env_checks_and_disk_space_return_real_windows_data() {
    let temp = TempDir::new().unwrap();
    let engine = InstallerEngine::with_defaults(temp.path().to_path_buf()).unwrap();
    let checks = engine.run_env_checks(temp.path());
    assert!(checks.len() >= 4);
    assert!(checks.iter().any(|c| c.key == "os"));
    assert!(checks.iter().any(|c| c.key == "disk"));
    assert!(checks.iter().any(|c| c.key == "memory"));
    assert!(checks.iter().any(|c| c.key == "terminal"));
    assert!(checks.iter().any(|c| c.key == "running_process"));
    assert!(!checks.iter().any(|c| c.key == "webview2"));
    assert!(!checks.iter().any(|c| c.key == "gpu_terminal"));

    let disk = engine.inspect_disk_space(temp.path());
    assert!(disk.valid);
    assert!(disk.free_bytes > 0);
    assert!(disk.writable);
}

#[test]
fn transactional_install_and_uninstall_succeed_without_touching_registry() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("install");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&payload_dir).unwrap();
    build_fixture_payload(&payload_dir);

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let sink = MemoryProgressSink::new();
    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir: data_dir.clone(),
        scope: InstallScope::CurrentUser,
        selected_components: vec!["sample_ext".to_string()],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    let receipt = engine.execute_install(&options, &sink).unwrap();
    assert_eq!(receipt.version, "2.4.0");
    assert!(install_dir.join("bin/codeagent.exe").is_file());
    assert!(install_dir.join("bin/tui/codeagent-tui.exe").is_file());
    assert!(install_dir.join("extensions/sample_ext/driver.txt").is_file());
    assert!(install_dir.join("install.complete").is_file());
    assert!(install_dir.join("install-receipt.json").is_file());
    assert!(data_dir.is_dir());

    let events = sink.snapshot();
    assert!(events.last().map(|e| e.percent) == Some(100));

    engine.execute_uninstall(&install_dir).unwrap();
    assert!(!install_dir.join("bin/codeagent.exe").exists());
    assert!(!install_dir.join("install-receipt.json").exists());
}

#[test]
fn bad_sha256_triggers_rollback() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("install");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&payload_dir).unwrap();
    build_fixture_payload(&payload_dir);

    // Corrupt manifest sha256
    let manifest_path = payload_dir.join("payload-manifest.json");
    let mut manifest: PayloadManifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.entries[0].sha256 = "0".repeat(64);
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let sink = MemoryProgressSink::new();
    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir,
        scope: InstallScope::CurrentUser,
        selected_components: vec![],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    let err = engine.execute_install(&options, &sink).unwrap_err();
    assert!(err.to_string().contains("SHA-256 mismatch"));
    assert!(!install_dir.join("install-receipt.json").exists());
}

#[test]
fn external_manifest_plugin_discovery_and_custom_rust_plugin_work() {
    struct CustomRustPlugin;
    impl InstallerPlugin for CustomRustPlugin {
        fn id(&self) -> &str {
            "enterprise.custom"
        }
        fn display_name(&self) -> &str {
            "Enterprise Custom"
        }
        fn components(&self) -> Vec<ComponentSpec> {
            vec![ComponentSpec {
                id: "audit_agent".to_string(),
                name_zh: "内网审计代理".to_string(),
                name_en: "Audit Agent".to_string(),
                desc_zh: "内网合规扩展".to_string(),
                desc_en: "Compliance agent".to_string(),
                size_mb: 5.0,
                required: false,
                default_selected: true,
                payload_path: None,
                source_plugin_id: self.id().to_string(),
                env_vars: Default::default(),
            }]
        }
        fn install_component(
            &self,
            component_id: &str,
            ctx: &PluginContext<'_>,
        ) -> Result<Vec<String>> {
            let rel = format!("extensions/{component_id}/active.flag");
            let abs = ctx.options.install_dir.join(&rel);
            fs::create_dir_all(abs.parent().unwrap())?;
            fs::write(&abs, b"ok")?;
            Ok(vec![rel])
        }
        fn after_install(
            &self,
            _ctx: &PluginContext<'_>,
            _receipt: &InstalledReceipt,
        ) -> Result<()> {
            Ok(())
        }
    }

    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let plugins_dir = payload_dir.join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    build_fixture_payload(&payload_dir);

    let ext_zip = plugins_dir.join("corp-ca.zip");
    create_zip(&ext_zip, &[("certs/corp-root.pem", b"CERT-DATA")]);

    let manifest_json = serde_json::json!({
        "id": "enterprise.corp_ca",
        "display_name": "Corporate Root CA",
        "api_version": 1,
        "components": [
            {
                "id": "corp_ca",
                "name_zh": "企业内网根证书",
                "name_en": "Enterprise Root CA",
                "desc_zh": "预置离线内网 HTTPS 信任链",
                "desc_en": "Preload air-gapped enterprise TLS CA",
                "size_mb": 1.2,
                "required": false,
                "default_selected": true,
                "payload_zip": "corp-ca.zip"
            }
        ]
    });
    fs::write(
        plugins_dir.join("corp-ca.plugin.json"),
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();

    let mut manager = PluginManager::new();
    installer_core::plugins::register_default_plugins(&mut manager);
    manager.register(CustomRustPlugin);
    let count = manager.discover_external_plugins(&[plugins_dir]).unwrap();
    assert_eq!(count, 2);

    let engine = InstallerEngine::new(Default::default(), payload_dir, manager);
    let comps = engine.list_components();
    assert!(comps.iter().any(|c| c.id == "audit_agent"));
    assert!(comps.iter().any(|c| c.id == "corp_ca"));

    let install_dir = temp.path().join("install");
    let sink = MemoryProgressSink::new();
    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir: temp.path().join("data"),
        scope: InstallScope::CurrentUser,
        selected_components: vec!["audit_agent".to_string(), "corp_ca".to_string()],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    engine.execute_install(&options, &sink).unwrap();
    assert!(install_dir.join("extensions/audit_agent/active.flag").is_file());
    assert!(install_dir.join("extensions/corp_ca/certs/corp-root.pem").is_file());
}

#[test]
fn external_profile_loads_components_and_env_checks() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    fs::create_dir_all(payload_dir.join("plugins")).unwrap();
    create_zip(
        &payload_dir.join("core.zip"),
        &[
            ("bin/codeagent.exe", b"stub-core"),
            ("bin/tui/codeagent-tui.exe", b"stub-tui"),
        ],
    );

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let ext_profile = repo_root.join("profiles/external");
    fs::copy(
        ext_profile.join("installer-profile.json"),
        payload_dir.join("installer-profile.json"),
    )
    .unwrap();

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let ids: Vec<String> = engine.list_components().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, vec!["core"]);

    let checks = engine.run_env_checks(temp.path());
    assert!(checks.iter().any(|c| c.key == "memory"));
    assert!(checks.iter().any(|c| c.key == "terminal"));
    assert!(checks.iter().any(|c| c.key == "running_process"));
}

#[test]
fn airgap_profile_customizes_env_checks_and_plugins() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    fs::create_dir_all(payload_dir.join("plugins")).unwrap();
    fs::create_dir_all(payload_dir.join("components")).unwrap();

    let core_zip = payload_dir.join("core.zip");
    create_zip(
        &core_zip,
        &[
            ("bin/codeagent.exe", b"stub-core"),
            ("bin/tui/codeagent-tui.exe", b"stub-tui"),
        ],
    );
    let ca_zip = payload_dir.join("components/corp_ca.zip");
    create_zip(&ca_zip, &[("corp.crt", b"AIRGAP-CA")]);

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let airgap_profile = repo_root.join("profiles/airgap-template");
    fs::copy(
        airgap_profile.join("installer-profile.json"),
        payload_dir.join("installer-profile.json"),
    )
    .unwrap();
    fs::copy(
        airgap_profile.join("plugins/airgap-extensions.plugin.json"),
        payload_dir.join("plugins/airgap-extensions.plugin.json"),
    )
    .unwrap();

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    assert!(engine.branding.build_label_zh.contains("内网隔离专版"));

    let ids: Vec<String> = engine.list_components().into_iter().map(|c| c.id).collect();
    assert_eq!(
        ids,
        vec!["core", "corp_ca", "offline_sandbox", "intranet_gateway"]
    );
    assert!(!ids.contains(&"browser".to_string()));

    let checks = engine.run_env_checks(temp.path());
    assert!(!checks.iter().any(|c| c.key == "terminal"));
    let bundle_check = checks
        .iter()
        .find(|c| c.key == "airgap_payload_bundle")
        .expect("airgap declarative file check should run");
    assert_eq!(
        bundle_check.status,
        installer_plugin_api::EnvCheckStatus::Pass
    );
    assert!(checks.iter().any(|c| c.key == "intranet_gateway_env"));

    let install_dir = temp.path().join("install");
    let sink = MemoryProgressSink::new();
    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir: temp.path().join("data"),
        scope: InstallScope::CurrentUser,
        selected_components: vec!["corp_ca".to_string(), "offline_sandbox".to_string()],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    engine.execute_install(&options, &sink).unwrap();
    assert!(install_dir.join("extensions/corp_ca/corp.crt").is_file());
    assert!(install_dir
        .join("extensions/offline_sandbox/extension.json")
        .is_file());

    engine.execute_uninstall(&install_dir).unwrap();
    assert!(!install_dir.join("extensions/corp_ca").exists());
}

#[test]
fn plugin_can_override_builtin_env_check_by_key() {
    use installer_plugin_api::{EnvCheckItem, EnvCheckStatus};

    struct OverrideTerminalPlugin;
    impl InstallerPlugin for OverrideTerminalPlugin {
        fn id(&self) -> &str {
            "custom.env_override"
        }
        fn display_name(&self) -> &str {
            "Env Override"
        }
        fn env_checks(&self, _install_dir: &Path) -> Vec<EnvCheckItem> {
            vec![EnvCheckItem {
                key: "terminal".to_string(),
                label_zh: "定制终端检测".to_string(),
                label_en: "Custom Terminal Check".to_string(),
                detail_zh: "已由插件覆盖".to_string(),
                detail_en: "Overridden by plugin".to_string(),
                badge_zh: "定制".to_string(),
                badge_en: "Custom".to_string(),
                status: EnvCheckStatus::Pass,
                required: false,
            }]
        }
    }

    let temp = TempDir::new().unwrap();
    let mut manager = PluginManager::new();
    installer_core::plugins::register_core_plugin(&mut manager, None, false);
    manager.register(OverrideTerminalPlugin);
    let engine = InstallerEngine::new(Default::default(), temp.path().to_path_buf(), manager);
    let checks = engine.run_env_checks(temp.path());
    let matches: Vec<_> = checks.iter().filter(|c| c.key == "terminal").collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].label_zh, "定制终端检测");
}

#[cfg(windows)]
#[test]
fn overwrite_install_stops_running_process_in_target_dir() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("install");
    let data_dir = temp.path().join("data");
    build_fixture_payload(&payload_dir);

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir,
        scope: InstallScope::CurrentUser,
        selected_components: vec![],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    let sink1 = MemoryProgressSink::new();
    engine.execute_install(&options, &sink1).unwrap();

    // Replace bin/codeagent.exe with a real Windows executable and keep it running to hold a file lock.
    let target_exe = install_dir.join("bin").join("codeagent.exe");
    let system_ping = Path::new(r"C:\Windows\System32\ping.exe");
    fs::copy(system_ping, &target_exe).unwrap();

    let mut child = std::process::Command::new(&target_exe)
        .args(["127.0.0.1", "-n", "30"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));

    let sink2 = MemoryProgressSink::new();
    let res = engine.execute_install(&options, &sink2);
    if res.is_err() {
        let _ = child.kill();
    }
    res.expect("overwrite install should stop locked process and succeed");

    let waited = child.try_wait().unwrap();
    assert!(
        waited.is_some(),
        "running bin/codeagent.exe inside install_dir should have been terminated"
    );

    let leftovers: Vec<_> = walkdir::WalkDir::new(&install_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(".tmp_extract")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "no .tmp_extract files should remain: {leftovers:?}"
    );
}

#[test]
fn detect_previous_install_restores_paths_components_and_options() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("custom_install");
    let data_dir = temp.path().join("custom_data");
    build_fixture_payload(&payload_dir);

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir: data_dir.clone(),
        scope: InstallScope::CurrentUser,
        selected_components: vec!["sample_ext".to_string()],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    let sink = MemoryProgressSink::new();
    engine.execute_install(&options, &sink).unwrap();

    let prev = engine
        .detect_previous_install_in_dirs(&[(install_dir.clone(), InstallScope::CurrentUser)])
        .expect("previous install should be detected from install-receipt.json");

    assert_eq!(prev.version, "2.4.0");
    assert_eq!(prev.install_dir, install_dir);
    assert_eq!(prev.data_dir, data_dir);
    assert_eq!(prev.scope, InstallScope::CurrentUser);
    assert!(prev.components.contains(&"core".to_string()));
    assert!(prev.components.contains(&"sample_ext".to_string()));
    assert!(!prev.desktop_shortcut);
    assert!(!prev.add_to_path);
    assert!(!prev.auto_start);
}

#[test]
fn install_dir_env_var_defaults_and_profile_override_work() {
    use installer_core::profile::apply_branding_override;
    use installer_plugin_api::{BrandingOverride, ProductBranding};

    let mut branding = ProductBranding::default();
    assert_eq!(branding.install_dir_env_var, "CLI_INSTALL_DIR");

    let ov = BrandingOverride {
        install_dir_env_var: Some("CUSTOM_CODEAGENT_HOME".to_string()),
        ..Default::default()
    };
    apply_branding_override(&mut branding, &ov);
    assert_eq!(branding.install_dir_env_var, "CUSTOM_CODEAGENT_HOME");
}

#[test]
fn uninstall_with_progress_streams_events_and_respects_remove_data_flag() {
    // Case 1: remove_data_dir = false preserves data_dir
    let temp1 = TempDir::new().unwrap();
    let payload1 = temp1.path().join("payload");
    let install1 = temp1.path().join("install");
    let data1 = temp1.path().join("data");
    build_fixture_payload(&payload1);

    let engine1 = InstallerEngine::with_defaults(payload1).unwrap();
    let install_sink = MemoryProgressSink::new();
    let opts1 = InstallOptions {
        install_dir: install1.clone(),
        data_dir: data1.clone(),
        scope: InstallScope::CurrentUser,
        selected_components: vec!["sample_ext".to_string()],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };
    engine1.execute_install(&opts1, &install_sink).unwrap();
    fs::write(data1.join("session.db"), b"keep-me").unwrap();

    let uninst_sink1 = MemoryProgressSink::new();
    engine1
        .execute_uninstall_with_progress(&install1, false, &uninst_sink1)
        .unwrap();
    assert!(!install1.exists());
    assert!(data1.join("session.db").is_file());
    let events1 = uninst_sink1.snapshot();
    assert!(events1.len() >= 5);
    assert_eq!(events1.last().map(|e| e.percent), Some(100));

    // Case 2: remove_data_dir = true deletes data_dir
    let temp2 = TempDir::new().unwrap();
    let payload2 = temp2.path().join("payload");
    let install2 = temp2.path().join("install");
    let data2 = temp2.path().join("data");
    build_fixture_payload(&payload2);

    let engine2 = InstallerEngine::with_defaults(payload2).unwrap();
    let opts2 = InstallOptions {
        install_dir: install2.clone(),
        data_dir: data2.clone(),
        scope: InstallScope::CurrentUser,
        selected_components: vec![],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };
    engine2
        .execute_install(&opts2, &MemoryProgressSink::new())
        .unwrap();
    fs::write(data2.join("session.db"), b"delete-me").unwrap();

    let uninst_sink2 = MemoryProgressSink::new();
    engine2
        .execute_uninstall_with_progress(&install2, true, &uninst_sink2)
        .unwrap();
    assert!(!install2.exists());
    assert!(!data2.exists());
    assert_eq!(uninst_sink2.snapshot().last().map(|e| e.percent), Some(100));
}

#[test]
fn default_config_dir_points_to_user_home_dot_cac() {
    use installer_core::paths::{default_paths, is_default_config_dir};
    use installer_plugin_api::ProductBranding;

    let branding = ProductBranding::default();
    assert_eq!(branding.default_data_subpath, ".cac");

    let (_, user_cfg) = default_paths(InstallScope::CurrentUser, &branding);
    let (_, all_cfg) = default_paths(InstallScope::AllUsers, &branding);
    assert_eq!(user_cfg, all_cfg);
    assert_eq!(
        user_cfg.file_name().and_then(|n| n.to_str()),
        Some(".cac")
    );
    assert!(is_default_config_dir(&user_cfg, &branding));
    assert!(!is_default_config_dir(
        &user_cfg.with_file_name("custom-cac"),
        &branding
    ));
}

#[test]
fn validate_config_dir_rejects_relative_and_invalid_paths() {
    use installer_core::paths::validate_config_dir;

    assert!(validate_config_dir(Path::new("")).is_err());
    assert!(validate_config_dir(Path::new(".cac")).is_err());
    if cfg!(windows) {
        assert!(validate_config_dir(Path::new(r"C:\Users\Dev\bad*path")).is_err());
        assert!(validate_config_dir(Path::new(r"C:\Users\Dev\.cac")).is_ok());
    } else {
        assert!(validate_config_dir(Path::new("/tmp/bad\0path")).is_err());
        assert!(validate_config_dir(Path::new("/home/dev/.cac")).is_ok());
    }
}

#[test]
fn current_hhmmss_returns_valid_hh_mm_ss() {
    let ts = installer_plugin_api::current_hhmmss();
    let parts: Vec<&str> = ts.split(':').collect();
    assert_eq!(parts.len(), 3);
    assert!(parts.iter().all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_digit())));
}

#[test]
fn auto_start_is_disabled_even_when_requested_in_options() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("install");
    let data_dir = temp.path().join("data");
    build_fixture_payload(&payload_dir);

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let options = InstallOptions {
        install_dir,
        data_dir,
        scope: InstallScope::CurrentUser,
        selected_components: vec![],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: true,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    let receipt = engine
        .execute_install(&options, &MemoryProgressSink::new())
        .unwrap();
    assert!(receipt.auto_start_name.is_none());
}

#[test]
fn default_install_dirs_prefer_d_drive_then_user_home_and_program_files() {
    use installer_core::paths::{default_paths, default_user_install_dir_with_d_drive_check};
    use installer_plugin_api::ProductBranding;

    let branding = ProductBranding::default();
    assert_eq!(branding.default_user_install_subpath, "CodeAgentCLI");
    assert_eq!(branding.default_all_users_install_subpath, "CodeAgentCLI");

    if cfg!(windows) {
        let with_d = default_user_install_dir_with_d_drive_check(&branding, || true);
        assert_eq!(with_d, Path::new(r"D:\CodeAgentCLI"));
    } else {
        let (user_inst, _) = default_paths(InstallScope::CurrentUser, &branding);
        assert_eq!(
            user_inst.file_name().and_then(|n| n.to_str()),
            Some("CodeAgentCLI")
        );
    }

    let without_d = default_user_install_dir_with_d_drive_check(&branding, || false);
    assert_eq!(
        without_d.file_name().and_then(|n| n.to_str()),
        Some("CodeAgentCLI")
    );
    assert!(
        !without_d.to_string_lossy().starts_with(r"D:\"),
        "fallback should target user profile instead of D:\\: {without_d:?}"
    );

    let (all_users_inst, _) = default_paths(InstallScope::AllUsers, &branding);
    assert_eq!(
        all_users_inst.file_name().and_then(|n| n.to_str()),
        Some("CodeAgentCLI")
    );
    if cfg!(windows) {
        assert!(
            all_users_inst.to_string_lossy().to_ascii_lowercase().contains("program files"),
            "all-users default install dir should live under Program Files: {all_users_inst:?}"
        );
    } else {
        assert_eq!(all_users_inst, Path::new("/opt/CodeAgentCLI"));
    }
}

#[test]
fn platform_matching_and_template_var_expansion_work() {
    use installer_plugin_api::{expand_template_vars, matches_platform};

    assert!(matches_platform(&[], "linux"));
    assert!(matches_platform(&["Linux".to_string()], "linux"));
    assert!(matches_platform(&["unix".to_string()], "linux"));
    assert!(!matches_platform(&["windows".to_string()], "linux"));
    assert!(matches_platform(&["windows".to_string()], "windows"));

    let install_dir = Path::new("/opt/CodeAgentCLI");
    let data_dir = Path::new("/home/dev/.cac");

    assert_eq!(
        expand_template_vars("${INSTALL_DIR}/tools:${BIN_DIR}:${DATA_DIR}", install_dir, data_dir),
        format!(
            "{}/tools:{}:{}",
            install_dir.display(),
            install_dir.join("bin").display(),
            data_dir.display()
        )
    );
}

#[test]
fn posix_and_fish_shell_env_scripts_and_rc_blocks_are_idempotent() {
    use installer_core::integration::{
        extract_install_dir_from_shell_content, remove_managed_shell_block, render_fish_env_script,
        render_posix_env_script, upsert_managed_shell_block, MANAGED_SHELL_END, MANAGED_SHELL_START,
    };

    let install_dir = Path::new("/opt/my 'codeagent'/dir");
    let env_vars = vec![
        ("CLI_INSTALL_DIR".to_string(), install_dir.to_string_lossy().to_string()),
        ("CUSTOM_VAR".to_string(), "value with 'quotes'".to_string()),
    ];

    let sh = render_posix_env_script(install_dir, true, &env_vars);
    assert!(sh.contains("export PATH="));
    assert!(sh.contains("export CLI_INSTALL_DIR='/opt/my '\\''codeagent'\\''/dir'"));
    assert!(sh.contains("export CUSTOM_VAR='value with '\\''quotes'\\'''"));

    let fish = render_fish_env_script(install_dir, true, &env_vars);
    assert!(fish.contains("set -gx PATH "));
    assert!(fish.contains("set -gx CLI_INSTALL_DIR "));

    let env_sh_path = Path::new("/home/dev/.local/share/CodeAgentCLI/env.sh");
    let initial_rc = "export FOO=bar\n";
    let once = upsert_managed_shell_block(initial_rc, env_sh_path);
    assert!(once.contains(MANAGED_SHELL_START));
    assert!(once.contains(MANAGED_SHELL_END));
    assert_eq!(
        extract_install_dir_from_shell_content(&once),
        Some(PathBuf::from("/home/dev/.local/share/CodeAgentCLI"))
    );

    let twice = upsert_managed_shell_block(&once, env_sh_path);
    assert_eq!(once, twice, "repeated upserts must remain idempotent");

    let cleaned = remove_managed_shell_block(&twice);
    assert!(!cleaned.contains(MANAGED_SHELL_START));
    assert!(cleaned.contains("export FOO=bar"));
}

#[test]
fn profile_and_component_env_vars_expand_and_filter_by_platform() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("install");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&payload_dir).unwrap();
    build_fixture_payload(&payload_dir);

    let profile = serde_json::json!({
        "profile_id": "custom-env",
        "display_name_zh": "测试区域配置",
        "display_name_en": "Test Profile",
        "env_vars": {
            "PROFILE_HOME_EXPANDED": "${DATA_DIR}/profile-cache"
        }
    });
    fs::write(
        payload_dir.join("installer-profile.json"),
        serde_json::to_vec_pretty(&profile).unwrap(),
    )
    .unwrap();

    let plugins_dir = payload_dir.join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    let current_platform = if cfg!(windows) { "windows" } else { "linux" };
    let other_platform = if cfg!(windows) { "linux" } else { "windows" };
    let plugin_manifest = serde_json::json!({
        "id": "platform.filter.test",
        "display_name": "Platform Filter Test",
        "version": "1.0.0",
        "platforms": [current_platform],
        "components": [
            {
                "id": "active_comp",
                "name_zh": "当前平台组件",
                "name_en": "Active Comp",
                "desc_zh": "desc",
                "desc_en": "desc",
                "size_mb": 0.1,
                "required": false,
                "default_selected": true,
                "platforms": [current_platform],
                "env_vars": {
                    "ACTIVE_COMP_BIN": "${BIN_DIR}"
                }
            },
            {
                "id": "inactive_comp",
                "name_zh": "其他平台组件",
                "name_en": "Inactive Comp",
                "desc_zh": "desc",
                "desc_en": "desc",
                "size_mb": 0.1,
                "required": false,
                "default_selected": true,
                "platforms": [other_platform],
                "env_vars": {
                    "INACTIVE_COMP_VAR": "should-not-appear"
                }
            }
        ]
    });
    fs::write(
        plugins_dir.join("platform_filter.plugin.json"),
        serde_json::to_vec_pretty(&plugin_manifest).unwrap(),
    )
    .unwrap();

    let engine = InstallerEngine::with_defaults(payload_dir).unwrap();
    let comps = engine.list_components();
    assert!(comps.iter().any(|c| c.id == "active_comp"));
    assert!(!comps.iter().any(|c| c.id == "inactive_comp"));

    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir: data_dir.clone(),
        scope: InstallScope::CurrentUser,
        selected_components: vec!["active_comp".to_string()],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };
    let receipt = engine
        .execute_install(&options, &MemoryProgressSink::new())
        .unwrap();
    assert_eq!(receipt.profile_id.as_deref(), Some("custom-env"));

    let resolved_env = engine.resolve_install_env_vars(
        &install_dir,
        &data_dir,
        &options.selected_components,
        true,
    );
    assert_eq!(
        resolved_env.get("PROFILE_HOME_EXPANDED").map(String::as_str),
        Some(format!("{}/profile-cache", data_dir.display()).as_str())
    );
    assert_eq!(
        resolved_env.get("ACTIVE_COMP_BIN").map(String::as_str),
        Some(install_dir.join("bin").display().to_string().as_str())
    );
    assert!(!resolved_env.contains_key("INACTIVE_COMP_VAR"));

    if !cfg!(windows) {
        assert!(receipt
            .configured_env_vars
            .iter()
            .any(|(k, v)| k == "PROFILE_HOME_EXPANDED"
                && v == &format!("{}/profile-cache", data_dir.display())));
    }

    let _ = engine.execute_uninstall(&install_dir);
}

#[test]
fn missing_manifest_after_engine_init_fails_payload_verification() {
    let temp = TempDir::new().unwrap();
    let payload_dir = temp.path().join("payload");
    let install_dir = temp.path().join("install");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&payload_dir).unwrap();
    build_fixture_payload(&payload_dir);

    // Engine loads payload-manifest.json at startup, then external cleanup removes it before install.
    let engine = InstallerEngine::with_defaults(payload_dir.clone()).unwrap();
    fs::remove_file(payload_dir.join("payload-manifest.json")).unwrap();

    let options = InstallOptions {
        install_dir: install_dir.clone(),
        data_dir,
        scope: InstallScope::CurrentUser,
        selected_components: vec![],
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    };

    let err = engine
        .execute_install(&options, &MemoryProgressSink::new())
        .unwrap_err();
    assert!(
        err.to_string().contains("missing payload manifest"),
        "unexpected error: {err}"
    );
    assert!(!install_dir.exists());
}

#[cfg(windows)]
#[test]
fn shell_execute_wait_blocks_until_child_completes_and_returns_exit_code() {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("elevated_child_done.txt");
    let escaped_marker = marker.display().to_string().replace('\'', "''");
    let ps_script = format!(
        "Start-Sleep -Milliseconds 150; [System.IO.File]::WriteAllText('{escaped_marker}', 'done'); exit 37"
    );
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let ps_exe = std::path::PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");

    let args = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-WindowStyle".to_string(),
        "Hidden".to_string(),
        "-Command".to_string(),
        ps_script,
    ];

    let child =
        installer_core::integration::spawn_shell_process_for_wait(&ps_exe, &args, None).unwrap();
    let exit_code = child.wait();
    assert_eq!(exit_code, 37);
    assert_eq!(fs::read_to_string(&marker).unwrap(), "done");
}

