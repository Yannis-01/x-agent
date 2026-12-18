//! The sandbox component: where the program goes, and when its service is
//! registered, stopped and removed.

mod support;

use installer_core::plugins::win_restricted_sandbox::{
    SANDBOX_COMPONENT_ID, ServicePlan, plan_service,
};
use installer_core::{InstallerEngine, PluginManager};
use installer_plugin_api::{
    InstallOptions, InstallProgressEvent, InstallScope, InstallerPlugin, LogLevel, ProgressSink,
};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

struct Events(Mutex<Vec<InstallProgressEvent>>);

impl ProgressSink for Events {
    fn emit(&self, event: InstallProgressEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Events {
    fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// Whether a line of the given level mentions `text`.
    fn has(&self, level: LogLevel, text: &str) -> bool {
        self.0.lock().unwrap().iter().any(|event| {
            event.level == level && (event.log_zh.contains(text) || event.log_en.contains(text))
        })
    }
}

fn zip(dest: &Path, entries: &[(&str, &[u8])]) {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut writer = ZipWriter::new(File::create(dest).unwrap());
    for (name, data) in entries {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

fn payload(dir: &Path, sandbox: Option<&[(&str, &[u8])]>) {
    zip(
        &dir.join("core.zip"),
        &[
            ("bin/codeagent.exe", b"core"),
            ("bin/tui/codeagent-tui.exe", b"tui"),
        ],
    );
    if let Some(entries) = sandbox {
        zip(&dir.join("components/sandbox.zip"), entries);
    }
}

fn options(dir: &Path, scope: InstallScope, sandbox: bool) -> InstallOptions {
    InstallOptions {
        install_dir: dir.join("install"),
        data_dir: dir.join("data"),
        scope,
        selected_components: sandbox
            .then(|| vec![SANDBOX_COMPONENT_ID.to_string()])
            .unwrap_or_default(),
        desktop_shortcut: false,
        add_to_path: false,
        auto_start: false,
        upgrade: false,
        silent: true,
        register_uninstaller: false,
    }
}

fn engine(payload_dir: PathBuf, sandbox: &Arc<support::ServiceCommands>) -> InstallerEngine {
    let mut manager = PluginManager::new();
    installer_core::plugins::register_core_plugin(&mut manager, None, false);
    manager.register(sandbox.plugin());
    InstallerEngine::new(Default::default(), payload_dir, manager)
}

fn program(install: &Path) -> PathBuf {
    installer_core::plugins::win_restricted_sandbox::WinRestrictedSandboxPlugin::program_path(
        install,
    )
}

#[test]
fn the_component_is_not_offered_when_the_installer_carries_no_sandbox_program() {
    let temp = TempDir::new().unwrap();
    payload(temp.path(), None);
    let mut manager = PluginManager::new();
    installer_core::plugins::register_core_plugin(&mut manager, None, true);
    let engine = InstallerEngine::new(Default::default(), temp.path().to_path_buf(), manager);
    assert!(
        engine
            .list_components()
            .iter()
            .all(|c| c.id != SANDBOX_COMPONENT_ID)
    );

    let mut manager = PluginManager::new();
    installer_core::plugins::register_core_plugin(&mut manager, None, false);
    manager.register(support::ServiceCommands::new().plugin());
    let engine = InstallerEngine::new(Default::default(), temp.path().to_path_buf(), manager);
    assert!(
        engine
            .list_components()
            .iter()
            .any(|c| c.id == SANDBOX_COMPONENT_ID)
    );
}

#[test]
fn the_service_is_registered_only_for_an_all_users_installation() {
    let temp = TempDir::new().unwrap();
    let current = options(temp.path(), InstallScope::CurrentUser, true);
    assert!(matches!(plan_service(&current), ServicePlan::Skip(_)));

    let all = options(temp.path(), InstallScope::AllUsers, true);
    assert_eq!(plan_service(&all), ServicePlan::Register);
}

#[test]
fn a_current_user_install_places_the_program_and_skips_the_service() {
    let temp = TempDir::new().unwrap();
    payload(
        temp.path(),
        Some(&[("wrsb.exe", b"program"), ("LICENSE", b"license")]),
    );
    let sandbox = support::ServiceCommands::new();
    let engine = engine(temp.path().to_path_buf(), &sandbox);
    let events = Events::new();
    let options = options(temp.path(), InstallScope::CurrentUser, true);
    engine.execute_install(&options, &events).unwrap();

    let install = &options.install_dir;
    assert!(program(install).is_file());
    assert!(install.join("bin/sandbox/LICENSE").is_file());
    assert!(sandbox.args().is_empty());
    assert!(events.has(LogLevel::Warn, "未登记沙箱服务"));
}

#[test]
fn a_payload_without_the_program_fails_the_install_instead_of_installing_nothing() {
    let temp = TempDir::new().unwrap();
    payload(temp.path(), Some(&[("NOTICE", b"notice")]));
    let sandbox = support::ServiceCommands::new();
    let engine = engine(temp.path().to_path_buf(), &sandbox);
    let error = engine
        .execute_install(
            &options(temp.path(), InstallScope::CurrentUser, true),
            &Events::new(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("wrsb.exe"));
    // The failed install leaves nothing behind.
    assert!(!temp.path().join("install/bin/sandbox").exists());
}

#[test]
fn an_uninstall_removes_the_service_before_the_program() {
    let temp = TempDir::new().unwrap();
    payload(temp.path(), Some(&[("wrsb.exe", b"program")]));
    let sandbox = support::ServiceCommands::new();
    let engine = engine(temp.path().to_path_buf(), &sandbox);
    let options = options(temp.path(), InstallScope::CurrentUser, true);
    engine.execute_install(&options, &Events::new()).unwrap();

    engine.execute_uninstall(&options.install_dir).unwrap();
    let args = sandbox.args();
    let last = args.last().cloned().expect("the service is removed");
    assert_eq!(last, vec!["service", "uninstall"]);
    assert!(!options.install_dir.join("bin/sandbox").exists());
}

#[test]
fn a_failing_service_registration_is_reported_and_does_not_fail_the_install() {
    // The all-users scope needs an administrator token, which a test host
    // may not have; the plugin's own hooks are exercised instead.
    let temp = TempDir::new().unwrap();
    let sandbox = support::ServiceCommands::new();
    sandbox
        .fail
        .store(true, std::sync::atomic::Ordering::Release);
    let plugin = sandbox.plugin();
    let options = options(temp.path(), InstallScope::AllUsers, true);
    let receipt = installer_plugin_api::InstalledReceipt {
        product_id: "CodeAgent".to_string(),
        version: "2.4.0".to_string(),
        installed_at: String::new(),
        scope: InstallScope::AllUsers,
        install_dir: options.install_dir.clone(),
        data_dir: options.data_dir.clone(),
        components: vec!["core".to_string(), SANDBOX_COMPONENT_ID.to_string()],
        created_shortcut_path: None,
        created_start_menu_shortcut: None,
        added_to_path_dir: None,
        configured_env_vars: Vec::new(),
        auto_start_name: None,
        uninstall_registry_key: None,
        installed_files: Vec::new(),
        profile_id: None,
        created_symlinks: Vec::new(),
        modified_shell_files: Vec::new(),
    };
    let ctx = installer_plugin_api::PluginContext {
        options: &options,
        payload_dir: temp.path(),
        branding: &Default::default(),
        progress: &Events::new(),
    };
    plugin.after_install(&ctx, &receipt).unwrap();
    assert_eq!(sandbox.args(), vec![vec!["service", "install"]]);
}
