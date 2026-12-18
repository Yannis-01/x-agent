//! 转录迁移的磁盘搬运层测试：`rename` 失败时回退 `copy + remove`（跨卷 EXDEV、目标父目录不存在
//! 等情形），以及目录递归搬运与"目标占用/源缺失"的判定。
//!
//! 这些都发生在 `spawn_blocking` 的同步闭包里，测试直接调用同一批函数。

use std::fs;
use std::path::Path;

use super::{MoveOutcome, MovePlan, copy_path, move_path, move_transcripts, remove_path};

/// 建一个带内容的文件。
fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

/// `rename` 因目标父目录不存在而失败：回退路径要自己建目录并复制，最后删掉源。
#[test]
fn move_path_falls_back_to_copy_when_rename_fails() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.v2.jsonl");
    write_file(&source, "line-1\n");
    let target = root.path().join("missing-parent").join("target.v2.jsonl");
    assert!(
        fs::rename(&source, &target).is_err(),
        "前置条件：目标父目录不存在时 rename 必然失败"
    );

    move_path(&source, &target).unwrap();

    assert_eq!(fs::read_to_string(&target).unwrap(), "line-1\n");
    assert!(!source.exists(), "回退路径必须删掉源文件");
}

/// 目录（含子目录与文件）同样先 rename、失败则递归复制后删除。
#[test]
fn move_path_moves_a_directory_tree() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("session-dir");
    write_file(
        &source.join("subagents").join("agent-a1.v2.jsonl"),
        "child\n",
    );
    let target = root.path().join("moved").join("session-dir");
    fs::create_dir_all(target.parent().unwrap()).unwrap();

    move_path(&source, &target).unwrap();

    assert!(!source.exists());
    assert_eq!(
        fs::read_to_string(target.join("subagents").join("agent-a1.v2.jsonl")).unwrap(),
        "child\n"
    );
}

/// 复制遇到已存在的目标文件时覆盖而不是失败（Windows 上 rename 失败后常走到这里）。
#[test]
fn copy_path_overwrites_an_existing_file() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source.v2.jsonl");
    write_file(&source, "new\n");
    let target = root.path().join("target.v2.jsonl");
    write_file(&target, "old\n");

    copy_path(&source, &target).unwrap();

    assert_eq!(fs::read_to_string(&target).unwrap(), "new\n");
    assert_eq!(fs::read_to_string(&source).unwrap(), "new\n", "复制不动源");
}

/// 源已不存在时 `remove_path` 视为成功（尽力清理语义）。
#[test]
fn remove_path_tolerates_a_missing_source() {
    let root = tempfile::tempdir().unwrap();
    remove_path(&root.path().join("gone.v2.jsonl")).unwrap();
}

/// 目标位置被占用：不搬任何东西。
#[test]
fn move_transcripts_reports_an_occupied_target() {
    let root = tempfile::tempdir().unwrap();
    let plan = plan_with_content(root.path(), "session-1");
    write_file(&plan.target_file, "occupied\n");

    assert!(matches!(
        move_transcripts(&plan),
        MoveOutcome::TargetOccupied
    ));
    assert!(plan.source_file.is_file(), "目标占用时源文件不动");
}

/// 源转录不在盘上：按"没有转录"上报。
#[test]
fn move_transcripts_reports_a_missing_source() {
    let root = tempfile::tempdir().unwrap();
    let plan = plan_with_content(root.path(), "session-1");
    fs::remove_file(&plan.source_file).unwrap();

    assert!(matches!(
        move_transcripts(&plan),
        MoveOutcome::SourceMissing
    ));
}

/// 正常路径：主文件与会话目录都搬到新项目目录。
#[test]
fn move_transcripts_moves_the_file_and_the_session_directory() {
    let root = tempfile::tempdir().unwrap();
    let plan = plan_with_content(root.path(), "session-1");

    assert!(matches!(move_transcripts(&plan), MoveOutcome::Moved));

    assert!(!plan.source_file.exists());
    assert!(!plan.source_dir.exists());
    assert!(plan.target_file.is_file());
    assert!(
        plan.target_dir
            .join("subagents")
            .join("agent-a1.v2.jsonl")
            .is_file()
    );
}

/// 没有会话目录（没有子代理转录）时只搬主文件。
#[test]
fn move_transcripts_works_without_a_session_directory() {
    let root = tempfile::tempdir().unwrap();
    let plan = plan_with_content(root.path(), "session-1");
    fs::remove_dir_all(&plan.source_dir).unwrap();

    assert!(matches!(move_transcripts(&plan), MoveOutcome::Moved));
    assert!(plan.target_file.is_file());
    assert!(!plan.target_dir.exists());
}

/// 建一份可执行迁移的路径计划：源项目目录里已有主文件与会话目录（含一个子代理文件）。
fn plan_with_content(root: &Path, session_id: &str) -> MovePlan {
    let source_project = root.join("projects").join("-w-a");
    let target_project = root.join("projects").join("-w-b");
    let source_file = source_project.join(format!("{session_id}.v2.jsonl"));
    let source_dir = source_project.join(session_id);
    write_file(&source_file, "line-1\n");
    write_file(
        &source_dir.join("subagents").join("agent-a1.v2.jsonl"),
        "child\n",
    );
    MovePlan {
        source_file,
        source_dir,
        target_file: target_project.join(format!("{session_id}.v2.jsonl")),
        target_dir: target_project.join(session_id),
    }
}
