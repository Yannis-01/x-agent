//! SDV for per-directory workspace settings isolation and cache refresh.
mod support;

use std::{
    fs,
    sync::{Arc, Mutex, atomic::AtomicUsize},
    time::Duration,
};

use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsStore};
use codeagent_plugin_memory_management::memory_workspace::{
    MemorySettings, MemoryWorkspace, MemoryWorkspaceConfig,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigSource, LayerStatus, SettingsValue, WorkspaceConfigView,
};
use context_management_contracts::{
    CancellationToken, SessionId,
    memory::{
        FindRelevantMemoriesOptions, MemoryIndex, MemoryIndexApi, MemoryIndexService,
        MemoryStatsService, RelevantMemory,
    },
};
use support::{FakeSettingsBackend, effective_view, layer, settings_document};

struct FakeIndex {
    results: Vec<RelevantMemory>,
    calls: Arc<AtomicUsize>,
    options: Arc<Mutex<Vec<FindRelevantMemoriesOptions>>>,
}

impl MemoryIndexApi for FakeIndex {
    fn register_index(
        &self,
        _: Arc<dyn MemoryIndex>,
    ) -> Result<(), context_management_contracts::memory::MemoryError> {
        Ok(())
    }
    fn unregister_index(
        &self,
        _: &Arc<dyn MemoryIndex>,
    ) -> Result<(), context_management_contracts::memory::MemoryError> {
        Ok(())
    }
    fn find_relevant(
        &self,
        _: &str,
        _: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, context_management_contracts::memory::MemoryError> {
        self.calls
            .fetch_add(1_usize, std::sync::atomic::Ordering::SeqCst);
        self.options.lock().unwrap().push(opts.clone());
        std::thread::sleep(Duration::from_millis(20));
        Ok(self.results.clone())
    }
}

fn write_md(path: &std::path::Path, description: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(
        path,
        format!("---\ntype: project\ndescription: {description}\n---\nbody\n"),
    )
    .unwrap();
}

fn base_config(root: &std::path::Path) -> MemoryWorkspaceConfig {
    let home = root.join("home");
    let base = root.join("base");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&base).unwrap();
    MemoryWorkspaceConfig {
        home_dir: Some(home),
        memory_base: Some(base),
        remote_memory_base: false,
        auto_memory_dir: None,
        managed_dir: None,
        additional_directories: Vec::new(),
        additional_assets_dir: None,
        include_external: false,
        settings: MemorySettings::default(),
    }
}

fn view_for(
    auto_dir: &std::path::Path,
    auto_enabled: bool,
    user_enabled: bool,
) -> WorkspaceConfigView {
    let layers = vec![
        layer(
            ConfigSource::User,
            if user_enabled {
                LayerStatus::Included
            } else {
                LayerStatus::Disabled
            },
        ),
        layer(ConfigSource::Additional, LayerStatus::Included),
        layer(ConfigSource::Project, LayerStatus::Included),
        layer(ConfigSource::Local, LayerStatus::Included),
    ];
    effective_view(settings_document(auto_enabled, Some(auto_dir), &[]), layers)
}

fn view_with_external(approve: Option<bool>) -> WorkspaceConfigView {
    let mut document = settings_document(true, None, &[]);
    if let Some(value) = approve {
        document.insert("includeExternal".into(), SettingsValue::Bool(value));
    }
    let layers = vec![
        layer(ConfigSource::User, LayerStatus::Included),
        layer(ConfigSource::Additional, LayerStatus::Included),
        ConfigLayer {
            source: ConfigSource::Project,
            status: LayerStatus::Included,
            values: Some(document.clone()),
            hash: None,
        },
        layer(ConfigSource::Local, LayerStatus::Included),
    ];
    effective_view(document, layers)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_external_approval_is_git_root_scoped_and_user_layer_always_allowed() {
    let root = tempfile::tempdir().unwrap();
    let repo_a = root.path().join("repo-a");
    let sub_a = repo_a.join("sub");
    let repo_b = root.path().join("repo-b");
    let sub_b = repo_b.join("sub");
    for directory in [
        repo_a.join(".git"),
        sub_a.clone(),
        repo_b.join(".git"),
        sub_b.clone(),
    ] {
        fs::create_dir_all(directory).unwrap();
    }
    let config = base_config(root.path());
    fs::create_dir_all(config.home_dir().join(".cac")).unwrap();
    fs::write(
        config.home_dir().join(".cac/AGENTS.md"),
        "user\n@include external user-ext.md\n",
    )
    .unwrap();
    fs::write(config.home_dir().join(".cac/user-ext.md"), "user external").unwrap();
    for (repo, name) in [(&repo_a, "ext-a"), (&repo_b, "ext-b")] {
        fs::write(
            repo.join("AGENTS.md"),
            format!("project\n@include external {name}.md\n"),
        )
        .unwrap();
        fs::write(repo.join(format!("{name}.md")), format!("{name} body")).unwrap();
    }
    let provider = FakeSettingsBackend::new()
        .with_view(&repo_a, view_with_external(Some(true)))
        .with_view(&repo_b, view_with_external(Some(false)))
        .provider();
    let workspace = MemoryWorkspace::new(config);

    let snapshot_a = workspace
        .resolve_directory_settings(Some(&provider), sub_a.to_str().unwrap())
        .await;
    assert!(snapshot_a.settings.include_external);
    let files_a = workspace
        .list_memory_files(sub_a.to_str().unwrap(), None, None)
        .unwrap()
        .files;
    assert!(
        files_a
            .iter()
            .any(|file| file.path.ends_with("user-ext.md"))
    );
    assert!(files_a.iter().any(|file| file.path.ends_with("ext-a.md")));
    assert!(
        files_a
            .iter()
            .find(|file| file.path.ends_with("ext-a.md"))
            .is_some_and(|file| file.parent.is_some())
    );

    let snapshot_b = workspace
        .resolve_directory_settings(Some(&provider), sub_b.to_str().unwrap())
        .await;
    assert!(!snapshot_b.settings.include_external);
    let files_b = workspace
        .list_memory_files(sub_b.to_str().unwrap(), None, None)
        .unwrap()
        .files;
    assert!(
        files_b
            .iter()
            .any(|file| file.path.ends_with("user-ext.md"))
    );
    assert!(!files_b.iter().any(|file| file.path.ends_with("ext-b.md")));
    assert!(files_b.iter().any(|file| file.path.ends_with("AGENTS.md")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_directory_settings_are_isolated_between_request_directories() {
    let root = tempfile::tempdir().unwrap();
    let dir_a = root.path().join("project-a");
    let dir_b = root.path().join("project-b");
    let mem_a = root.path().join("mem-a");
    let mem_b = root.path().join("mem-b");
    for directory in [&dir_a, &dir_b, &mem_a, &mem_b] {
        fs::create_dir_all(directory).unwrap();
    }
    let config = base_config(root.path());
    write_md(&config.home_dir().join(".cac/AGENTS.md"), "user");
    write_md(&mem_a.join("a_only.md"), "a");
    write_md(&mem_b.join("b_only.md"), "b");
    let provider = FakeSettingsBackend::new()
        .with_view(&dir_a, view_for(&mem_a, true, false))
        .with_view(&dir_b, view_for(&mem_b, true, true))
        .provider();
    let workspace = MemoryWorkspace::new(config);

    let snapshot_a = workspace
        .resolve_directory_settings(Some(&provider), dir_a.to_str().unwrap())
        .await;
    assert_eq!(
        snapshot_a.settings.auto_memory_directory.as_deref(),
        Some(mem_a.to_str().unwrap())
    );
    assert!(!snapshot_a.settings.user_settings_enabled);
    let files_a = workspace
        .list_memory_files(dir_a.to_str().unwrap(), None, None)
        .unwrap()
        .files;
    assert!(files_a.iter().any(|file| file.path.ends_with("a_only.md")));
    assert!(!files_a.iter().any(|file| file.path.ends_with("b_only.md")));
    assert!(!files_a.iter().any(|file| file.path.ends_with("AGENTS.md")));

    let snapshot_b = workspace
        .resolve_directory_settings(Some(&provider), dir_b.to_str().unwrap())
        .await;
    assert_eq!(
        snapshot_b.settings.auto_memory_directory.as_deref(),
        Some(mem_b.to_str().unwrap())
    );
    assert!(snapshot_b.settings.user_settings_enabled);
    let files_b = workspace
        .list_memory_files(dir_b.to_str().unwrap(), None, None)
        .unwrap()
        .files;
    assert!(files_b.iter().any(|file| file.path.ends_with("b_only.md")));
    assert!(!files_b.iter().any(|file| file.path.ends_with("a_only.md")));
    assert!(files_b.iter().any(|file| file.path.ends_with("AGENTS.md")));

    // Directory A's cached snapshot stays isolated after resolving B.
    let files_a_again = workspace
        .list_memory_files(dir_a.to_str().unwrap(), None, None)
        .unwrap()
        .files;
    assert!(
        files_a_again
            .iter()
            .any(|file| file.path.ends_with("a_only.md"))
    );
    assert!(
        !files_a_again
            .iter()
            .any(|file| file.path.ends_with("b_only.md"))
    );

    workspace.invalidate_directory_settings(dir_a.to_str().unwrap());
    assert!(
        workspace
            .directory_settings_snapshot(dir_a.to_str().unwrap())
            .settings
            .auto_memory_directory
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdv_prefetch_uses_per_directory_settings_not_global_config() {
    let root = tempfile::tempdir().unwrap();
    let dir_disabled = root.path().join("project-disabled");
    let dir_enabled = root.path().join("project-enabled");
    let mem_disabled = root.path().join("mem-disabled");
    let mem_enabled = root.path().join("mem-enabled");
    for directory in [&dir_disabled, &dir_enabled, &mem_disabled, &mem_enabled] {
        fs::create_dir_all(directory).unwrap();
    }
    let config = base_config(root.path());
    write_md(&mem_disabled.join("disabled.md"), "disabled");
    let hit_path = mem_enabled.join("enabled.md");
    write_md(&hit_path, "enabled");
    let provider = FakeSettingsBackend::new()
        .with_view(&dir_disabled, view_for(&mem_disabled, false, true))
        .with_view(&dir_enabled, view_for(&mem_enabled, true, true))
        .provider();
    let index = Arc::new(MemoryIndexService::new(Box::new(FakeIndex {
        results: vec![RelevantMemory {
            path: hit_path.to_string_lossy().into_owned(),
            mtime_ms: 1,
            description: "enabled".into(),
            score_ratio: 1.0,
        }],
        calls: Arc::new(AtomicUsize::new(0)),
        options: Arc::new(Mutex::new(Vec::new())),
    })));
    let stats = Arc::new(MemoryStatsService::new(Box::new(MemoryStatsStore::new(
        MemoryStatsConfig::default(),
    ))));
    let workspace = MemoryWorkspace::new(config).with_services(index, stats);

    workspace
        .resolve_directory_settings(Some(&provider), dir_disabled.to_str().unwrap())
        .await;
    assert!(!workspace.start_relevant_memory_prefetch(
        &SessionId::from("session-disabled"),
        dir_disabled.to_str().unwrap(),
        "rust memory",
        &[],
        CancellationToken::new(),
    ));
    workspace
        .resolve_directory_settings(Some(&provider), dir_enabled.to_str().unwrap())
        .await;
    assert!(workspace.start_relevant_memory_prefetch(
        &SessionId::from("session-enabled"),
        dir_enabled.to_str().unwrap(),
        "rust memory",
        &[],
        CancellationToken::new(),
    ));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let attachments =
        workspace.take_ready_relevant_memories(&SessionId::from("session-enabled"), &[]);
    assert!(
        attachments
            .iter()
            .any(|attachment| attachment.subtype == "relevant_memories")
    );
}
