//! Workflow 脚本发现的集成测试。
//!
//! 通过公开接口 `discover` 验证来源覆盖、排序、过滤与跳过规则；测试目录建在
//! 系统临时目录下，用唯一后缀隔离并在析构时删除。

use std::fs;
use std::path::{Path, PathBuf};

use codeagent_plugin_execution_plans::workflow::discovery::{
    MAX_SCRIPT_BYTES, discover, is_valid_name,
};
use workflow_contracts::{DiscoveryRoot, WorkflowSource};

const VALID: &str = "export const meta = { name: 'demo', description: '演示', phases: [{ title: '执行' }] }\nreturn 1";

/// 测试用临时目录：唯一后缀 + 析构清理。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("codeagent-wf-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.path.join(name), content).expect("write test script");
    }

    fn root(&self, source: WorkflowSource) -> DiscoveryRoot {
        DiscoveryRoot::new(source, self.path.clone())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn missing_directory_yields_empty() {
    let missing =
        std::env::temp_dir().join(format!("codeagent-wf-missing-{}", uuid::Uuid::new_v4()));
    let roots = [DiscoveryRoot::new(WorkflowSource::Project, missing)];
    assert!(discover(&roots).is_empty());
}

#[test]
fn scripts_are_sorted_by_name_and_carry_source() {
    let dir = TempDir::new("sorted");
    dir.write("b.js", VALID);
    dir.write("a.js", VALID);
    let roots = [dir.root(WorkflowSource::User)];
    let found = discover(&roots);
    let names: Vec<_> = found.iter().map(|script| script.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(found[0].source, WorkflowSource::User);
    assert_eq!(found[0].path, dir.path().join("a.js"));
}

#[test]
fn higher_priority_root_overrides_same_name() {
    let low = TempDir::new("low");
    low.write("same.js", VALID);
    let high = TempDir::new("high");
    high.write("same.js", VALID);
    let roots = [
        low.root(WorkflowSource::Bundled),
        high.root(WorkflowSource::Project),
    ];
    let found = discover(&roots);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].source, WorkflowSource::Project);
    assert_eq!(found[0].path, high.path().join("same.js"));
}

#[test]
fn non_js_files_are_skipped() {
    let dir = TempDir::new("non-js");
    dir.write("note.txt", VALID);
    dir.write("script.js", VALID);
    let found = discover(&[dir.root(WorkflowSource::Project)]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "script");
}

#[test]
fn oversized_scripts_are_skipped() {
    let dir = TempDir::new("oversized");
    let content = format!("{VALID}\n//{}", "x".repeat(MAX_SCRIPT_BYTES as usize));
    dir.write("big.js", &content);
    assert!(discover(&[dir.root(WorkflowSource::Project)]).is_empty());
}

#[test]
fn invalid_script_is_skipped() {
    let dir = TempDir::new("invalid");
    dir.write("broken.js", "interface Broken {}\nreturn 1");
    assert!(discover(&[dir.root(WorkflowSource::Project)]).is_empty());
}

#[test]
fn invalid_file_name_is_skipped() {
    let dir = TempDir::new("bad-name");
    dir.write("bad name.js", VALID);
    assert!(discover(&[dir.root(WorkflowSource::Project)]).is_empty());
}

#[test]
fn name_rules_follow_asset_conventions() {
    assert!(is_valid_name("refactor"));
    assert!(is_valid_name("ns:name"));
    assert!(is_valid_name("a-b_c"));
    assert!(!is_valid_name(""));
    assert!(!is_valid_name("bad/name"));
    assert!(!is_valid_name("bad name"));
    assert!(is_valid_name(&"a".repeat(128)));
    assert!(!is_valid_name(&"a".repeat(129)));
}

#[test]
fn empty_roots_yield_empty() {
    assert!(discover(&[]).is_empty());
}
