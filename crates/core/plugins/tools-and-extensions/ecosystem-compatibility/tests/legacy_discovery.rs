//! 旧扩展脚本的发现：环境覆盖、目录扫描、配置声明、npm 入口与登记 ID。

use codeagent_plugin_ecosystem_compatibility::discovery::{
    bare_package_name, configured_extensions, deduplicate_extension_paths, extension_id,
    npm_entrypoint, npm_extensions, npm_package_name, package_version, paths_from_list, plugin_ids,
    requested_version, scan_extension_directories, scan_extensions,
};
use std::ffi::OsStr;
use std::sync::{Arc, Mutex};
use subprocess_contracts::{
    CapturedStream, SubprocessEnvironment, SubprocessError, SubprocessExecutor,
    SubprocessExecutorService, SubprocessFuture, SubprocessHandle, SubprocessOutcome,
    SubprocessSpec,
};

/// 记录 spawn 的执行器；resolve 永远成功，wait 返回成功。
struct RecordingExecutor {
    specs: Arc<Mutex<Vec<SubprocessSpec>>>,
}

impl SubprocessExecutor for RecordingExecutor {
    fn resolve_executable<'a>(
        &'a self,
        _: &'a OsStr,
        _: &'a SubprocessEnvironment,
    ) -> SubprocessFuture<'a, std::path::PathBuf> {
        Box::pin(async { Ok(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fake-npm")) })
    }

    fn spawn(&self, spec: SubprocessSpec) -> Result<Arc<dyn SubprocessHandle>, SubprocessError> {
        self.specs.lock().unwrap().push(spec);
        Ok(Arc::new(SuccessHandle))
    }
}

struct SuccessHandle;

impl SubprocessHandle for SuccessHandle {
    fn wait(&self) -> SubprocessFuture<'_, SubprocessOutcome> {
        Box::pin(async {
            Ok(SubprocessOutcome {
                exit_code: Some(0),
                signal: None,
                stdout: CapturedStream::default(),
                stderr: CapturedStream::default(),
            })
        })
    }

    fn terminate(&self) -> SubprocessFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn ut_discovery_accepts_only_existing_configured_scripts() {
    let entries = paths_from_list("missing.ts;;demo.ts");
    assert!(entries.is_empty());
}

#[test]
fn ut_directory_discovery_sorts_supported_scripts() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("b.ts"), "").unwrap();
    std::fs::write(directory.path().join("a.mjs"), "").unwrap();
    std::fs::write(directory.path().join("ignored.txt"), "").unwrap();
    let entries = scan_extensions(directory.path().to_path_buf()).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].ends_with("a.mjs"));
    assert!(entries[1].ends_with("b.ts"));
}

#[test]
fn ut_plugin_ids_load_user_and_project_duplicates() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let user_entry = user.path().join("demo.ts");
    let project_entry = project.path().join("demo.ts");
    std::fs::write(&user_entry, "").unwrap();
    std::fs::write(&project_entry, "").unwrap();
    let ids = plugin_ids(&[user_entry, project_entry]);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].0, "demo@local");
    assert_eq!(ids[1].0, "demo@local-2");
}

#[test]
fn ut_plugin_ids_use_package_and_npm_names() {
    let local = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(local.path().join("pkg")).unwrap();
    std::fs::write(
        local.path().join("pkg/package.json"),
        r#"{"name":"@scope/demo"}"#,
    )
    .unwrap();
    std::fs::write(local.path().join("pkg/index.ts"), "").unwrap();
    let npm = tempfile::tempdir().unwrap();
    let npm_entry = npm
        .path()
        .join("extensions/packages/demo/node_modules/@scope/demo/index.js");
    std::fs::create_dir_all(npm_entry.parent().unwrap()).unwrap();
    std::fs::write(&npm_entry, "").unwrap();

    let ids = plugin_ids(&[local.path().join("pkg/index.ts"), npm_entry]);

    assert_eq!(ids[0].0, "demo@local");
    assert_eq!(ids[1].0, "demo@npm");
}

#[test]
fn ut_discovery_collects_user_and_project_scripts() {
    let user = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(user.path().join("extensions")).unwrap();
    std::fs::create_dir_all(project.path().join(".cac/extensions")).unwrap();
    std::fs::write(user.path().join("extensions/user.ts"), "").unwrap();
    std::fs::write(project.path().join(".cac/extensions/project.ts"), "").unwrap();
    let entries = scan_extension_directories(vec![
        user.path().join("extensions"),
        project.path().join(".cac/extensions"),
    ]);
    assert_eq!(entries.len(), 2);
    assert!(entries[0].ends_with("user.ts"));
    assert!(entries[1].ends_with("project.ts"));
}

#[test]
fn ut_configured_extensions_reads_local_entries() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("demo.ts");
    std::fs::write(&script, "").unwrap();
    let config = root.path().join("extensions.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "extensions": [
                "./demo.ts",
                ["./demo.ts", { "answer": 42 }],
                { "path": "./demo.ts", "options": { "answer": 42 } },
                "npm-package",
                "missing.ts"
            ]
        })
        .to_string(),
    )
    .unwrap();

    let entries = configured_extensions(vec![(config, root.path().to_path_buf())]);

    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|entry| entry == &script));
}

#[test]
fn ut_configured_entries_are_deduplicated_after_auto_scan() {
    let root = tempfile::tempdir().unwrap();
    let script = root.path().join("demo.ts");
    std::fs::write(&script, "").unwrap();

    let entries = deduplicate_extension_paths(vec![
        script.clone(),
        root.path().join("./demo.ts"),
        script.clone(),
    ]);

    assert_eq!(entries, vec![script]);
}

#[test]
fn ut_npm_entries_and_entrypoints_are_resolved() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("extensions.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "extensions": [
                "demo-extension",
                ["demo-extension", { "version": "1.2.3", "registry": "https://example.invalid" }],
                "./demo.ts"
            ]
        })
        .to_string(),
    )
    .unwrap();

    let entries = npm_extensions(vec![(config, root.path().to_path_buf())]);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].spec, "demo-extension");
    assert_eq!(
        entries[1].options.get("version"),
        Some(&serde_json::json!("1.2.3"))
    );
    assert_eq!(entries[1].spec, "demo-extension");

    let package = root.path().join("node_modules/demo-extension");
    std::fs::create_dir_all(package.join("dist")).unwrap();
    std::fs::write(
        package.join("package.json"),
        serde_json::json!({"version": "1.2.3", "main": "./dist/entry.js"}).to_string(),
    )
    .unwrap();
    std::fs::write(package.join("dist/entry.js"), "export {}\n").unwrap();

    assert_eq!(package_version(&package).as_deref(), Some("1.2.3"));
    assert_eq!(
        npm_entrypoint(&package),
        Some(package.join("dist/entry.js"))
    );
    assert_eq!(bare_package_name("demo-extension"), "demo-extension");
    assert_eq!(bare_package_name("@scope/demo@1.2.3"), "@scope/demo");
}

#[test]
fn ut_npm_entrypoint_resolves_conditional_exports() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("dist")).unwrap();
    std::fs::write(root.path().join("dist/index.mjs"), "").unwrap();
    std::fs::write(
        root.path().join("package.json"),
        r#"{"name":"pkg","exports":{".":{"import":"./dist/index.mjs"}}}"#,
    )
    .unwrap();

    assert_eq!(
        npm_entrypoint(root.path()),
        Some(root.path().join("dist/index.mjs"))
    );
}

#[test]
fn ut_legacy_prefixed_id_is_skipped() {
    let directory = tempfile::tempdir().unwrap();
    let colliding = directory.path().join("plugin-extension:x.ts");
    let ordinary = directory.path().join("demo.ts");
    std::fs::write(&colliding, "").unwrap();
    std::fs::write(&ordinary, "").unwrap();

    let ids = plugin_ids(&[colliding, ordinary]);

    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].0, "demo@local");
}

#[test]
fn ut_load_request_uses_file_stem_and_parent() {
    let directory = tempfile::tempdir().unwrap();
    let entry = directory.path().join("demo.ts");
    std::fs::write(&entry, "").unwrap();
    let request = codeagent_plugin_ecosystem_compatibility::discovery::load_request(
        &entry,
        "test-workspace",
        "demo".to_owned(),
    );
    assert_eq!(request.plugin_id, "demo");
    assert_eq!(request.directory, directory.path().to_string_lossy());
    assert_eq!(request.worktree, directory.path().to_string_lossy());
}

#[test]
fn ut_package_and_version_helpers() {
    assert_eq!(npm_package_name("@scope/demo@1.0.0"), "_scope_demo_1_0_0");
    assert_eq!(
        requested_version("pkg@1.2.3", &serde_json::Map::new()).as_deref(),
        Some("1.2.3")
    );
    let mut options = serde_json::Map::new();
    options.insert("version".to_owned(), serde_json::json!("2.0.0"));
    assert_eq!(requested_version("pkg", &options).as_deref(), Some("2.0.0"));
    let directory = tempfile::tempdir().unwrap();
    let entry = directory.path().join("index.ts");
    std::fs::write(&entry, "").unwrap();
    assert_eq!(
        extension_id(&entry),
        format!(
            "{}@local",
            directory.path().file_name().unwrap().to_string_lossy()
        )
    );
}

fn npm_entry(spec: &str) -> codeagent_plugin_ecosystem_compatibility::NpmExtension {
    codeagent_plugin_ecosystem_compatibility::NpmExtension {
        spec: spec.to_owned(),
        options: serde_json::Map::new(),
    }
}

#[tokio::test]
async fn ut_npm_install_spawns_through_the_subprocess_service() {
    let specs = Arc::new(Mutex::new(Vec::new()));
    let service = SubprocessExecutorService::new(RecordingExecutor {
        specs: Arc::clone(&specs),
    });
    let root = tempfile::tempdir().unwrap();
    let package_root = root.path().join("packages");

    // 没有缓存版本：必须通过子进程服务执行 npm install。
    let installed = codeagent_plugin_ecosystem_compatibility::discovery::install_npm_extensions(
        Some(&service),
        &[npm_entry("demo-extension")],
        &package_root,
    )
    .await;

    let specs = specs.lock().unwrap();
    assert_eq!(specs.len(), 1, "npm install must spawn once");
    assert!(specs[0].args.iter().any(|arg| arg == "install"));
    assert!(specs[0].args.iter().any(|arg| arg == "--ignore-scripts"));
    assert!(
        specs[0].cwd.ends_with("demo-extension"),
        "the install runs inside the isolated package directory"
    );
    // 执行器没有真正写入包文件，所以没有可用的入口。
    assert!(installed.is_empty());
}

#[tokio::test]
async fn ut_npm_install_is_skipped_without_a_subprocess_service() {
    let root = tempfile::tempdir().unwrap();
    let installed = codeagent_plugin_ecosystem_compatibility::discovery::install_npm_extensions(
        None,
        &[npm_entry("demo-extension")],
        &root.path().join("packages"),
    )
    .await;

    assert!(
        installed.is_empty(),
        "npm entries are skipped, never installed inline"
    );
    assert!(
        !root.path().join("packages").exists(),
        "nothing is written when the service is absent"
    );
}
