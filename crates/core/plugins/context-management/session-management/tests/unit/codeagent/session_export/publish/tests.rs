use super::*;
use std::io::ErrorKind;

#[test]
fn staged_file_publishes_once_and_reports_the_byte_count() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.txt");
    let mut staged = StagedFile::create(dir.path()).unwrap();
    // 字节数按 UTF-8 计：`é` 占两个字节。
    assert_eq!(staged.write("héllo\n").unwrap(), 7_u64);
    assert_eq!(staged.write("again\n").unwrap(), 6_u64);
    assert_eq!(staged.publish(&target).unwrap(), 13_u64);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "héllo\nagain\n");
    // 目录里只有发布出来的目标文件，没有暂存残留。
    assert_eq!(entries(dir.path()), ["out.txt"]);
}

#[test]
fn staged_file_never_overwrites_an_existing_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.txt");
    std::fs::write(&target, "original").unwrap();
    let mut staged = StagedFile::create(dir.path()).unwrap();
    staged.write("replacement").unwrap();
    assert_eq!(
        staged.publish(&target).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    // 原文件不变，暂存文件已清理。
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
    assert_eq!(entries(dir.path()), ["out.txt"]);
}

#[test]
fn staged_file_leaves_nothing_behind_when_abandoned() {
    let dir = tempfile::tempdir().unwrap();
    let mut staged = StagedFile::create(dir.path()).unwrap();
    staged.write("half written").unwrap();
    // 取消或失败：未发布就丢弃，目标目录里不留下残片。
    drop(staged);
    assert_eq!(entries(dir.path()), Vec::<String>::new());
}

#[test]
fn staged_file_reports_a_missing_output_directory() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert_eq!(
        StagedFile::create(&missing).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

fn entries(directory: &std::path::Path) -> Vec<String> {
    let mut names = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}
