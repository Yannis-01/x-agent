use codeagent_plugin_git::{Activation, Factory, GitPlugin, GitPluginConfig};
use cordis_plugin_sdk::Runtime;
use git_contracts::GitService;
use std::path::Path;
use std::process::Command;

pub fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

pub fn init_test_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "Test User"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(root.join("docs/guide.md"), "guide\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);
    dir
}

pub async fn activate_git() -> (Runtime, Activation, GitService) {
    codeagent_environment_host::ensure_test_host();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, GitPlugin, GitPluginConfig::default())
        .await
        .unwrap();
    let svc = ctx
        .get::<GitService>()
        .unwrap()
        .call(|s, _| s.clone())
        .unwrap();

    (runtime, activation, svc)
}
