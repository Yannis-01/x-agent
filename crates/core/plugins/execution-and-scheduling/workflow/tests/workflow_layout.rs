//! 工作区布局的集成测试：脚本根、产物根与目录名净化。

use codeagent_plugin_execution_plans::workflow::layout::{WorkspaceLayout, sanitize_path};
use workflow_contracts::WorkflowSource;

#[test]
fn sanitizes_paths_like_the_reference_layout() {
    assert_eq!(
        sanitize_path(std::path::Path::new(r"C:\code\ts\CodeAgent")),
        "C--code-ts-CodeAgent"
    );
    assert_eq!(
        sanitize_path(std::path::Path::new("/home/u/proj")),
        "-home-u-proj"
    );
    assert_eq!(sanitize_path(std::path::Path::new("")), "-");
}

#[test]
fn derives_storage_and_run_roots() {
    let layout = WorkspaceLayout::new("/home/u/.codeagent-config", "/home/u/proj");
    assert_eq!(
        layout.storage_root(),
        std::path::PathBuf::from("/home/u/.codeagent-config/projects/-home-u-proj")
    );
    assert_eq!(
        layout.runs_root(),
        std::path::PathBuf::from("/home/u/.codeagent-config/projects/-home-u-proj/workflows")
    );
}

#[test]
fn discovery_roots_are_user_then_project() {
    let layout = WorkspaceLayout::new("/home/u/.codeagent-config", "/home/u/proj");
    let roots = layout.discovery_roots();
    assert_eq!(roots.len(), 2);
    assert_eq!(roots[0].source, WorkflowSource::User);
    assert_eq!(
        roots[0].directory,
        std::path::PathBuf::from("/home/u/.codeagent-config/workflows")
    );
    assert_eq!(roots[1].source, WorkflowSource::Project);
    assert_eq!(
        roots[1].directory,
        std::path::PathBuf::from("/home/u/proj/.codeagent-config/workflows")
    );
}
