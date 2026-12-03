use super::*;
use context_management_contracts::session_management::session::MessageRole;

use crate::support;

#[test]
fn sanitize_filename_keeps_spaces_and_replaces_only_unsafe_characters() {
    // 空格与其余可打印字符原样保留，非 ASCII 字母也不例外。
    assert_eq!(sanitize_filename("Fix login"), "Fix login");
    assert_eq!(sanitize_filename("修复 login"), "修复 login");
    // 路径分隔符。
    assert_eq!(sanitize_filename("a/b\\c"), "a_b_c");
    // Windows 禁用字符：: " * ? < > |
    assert_eq!(sanitize_filename("a:b\"c*d?e<f>g|h"), "a_b_c_d_e_f_g_h");
    // 控制字符。
    assert_eq!(sanitize_filename("tab\there\nnow"), "tab_here_now");
}

#[test]
fn sanitize_filename_collapses_trims_and_falls_back() {
    // 连续的 `_` 合并为一个，首尾的 `_` 与空白去掉。
    assert_eq!(sanitize_filename("///a//b///"), "a_b");
    assert_eq!(sanitize_filename("  __Fix login__  "), "Fix login");
    assert_eq!(sanitize_filename("Fix: login/review?"), "Fix_ login_review");
    // 净化后为空：回退 `session`。
    assert_eq!(sanitize_filename("??"), "session");
    assert_eq!(sanitize_filename("   "), "session");
    assert_eq!(sanitize_filename(""), "session");
}

#[test]
fn export_filenames_carry_exactly_one_txt_suffix() {
    assert_eq!(with_txt_suffix("out"), "out.txt");
    assert_eq!(with_txt_suffix("notes.txt"), "notes.txt");
    assert_eq!(title_filename("Fix login"), "Fix login.txt");
    assert_eq!(title_filename("??"), "session.txt");
}

#[test]
fn plain_filename_accepts_only_a_single_normal_component() {
    assert_eq!(plain_filename("out").unwrap(), "out");
    assert_eq!(plain_filename("notes.txt").unwrap(), "notes.txt");
    // 空串、`.`、`..` 与带分隔符的名字都不是纯文件名。
    for rejected in ["", ".", "..", "../escape.txt", "sub/out.txt", "/abs.txt"] {
        assert!(
            matches!(plain_filename(rejected), Err(SessionError::InvalidInput(_))),
            "{rejected:?}"
        );
    }
    // Windows 上盘符、UNC 与 verbatim 前缀同样不是纯文件名（其他平台上这些只是普通字符）。
    #[cfg(windows)]
    for rejected in [
        r"C:\abs.txt",
        r"C:abs.txt",
        r"\\server\share\abs.txt",
        r"\\?\C:\abs.txt",
        r"..\escape.txt",
    ] {
        assert!(
            matches!(plain_filename(rejected), Err(SessionError::InvalidInput(_))),
            "{rejected:?}"
        );
    }
}

#[test]
fn render_export_writes_the_header_then_each_message_in_order() {
    let sid = SessionId::from("s");
    let first = support::user_message("msg-1", "hi");
    let mut second = support::user_message("msg-2", "again");
    second.role = MessageRole::Assistant;
    second.timestamp = "2026-12-01T00:00:01.000Z".into();
    assert_eq!(
        render_export(&sid, Path::new("/w"), &[first, second]),
        "# codeagent session export\nsession: s\ncwd: /w\n\n\
         ## [] user (msg-1)\nhi\n\
         ## [2026-12-01T00:00:01.000Z] assistant (msg-2)\nagain\n"
    );
    // 没有消息时只有文件头。
    assert_eq!(
        render_export(&sid, Path::new("/w"), &[]),
        "# codeagent session export\nsession: s\ncwd: /w\n\n"
    );
}

#[test]
fn write_new_file_creates_the_file_once_and_reports_the_byte_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.txt");
    // 字节数按 UTF-8 计：`é` 占两个字节。
    assert_eq!(write_new_file(&path, "héllo\n").unwrap(), 7);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "héllo\n");
    // 已存在的文件不被覆盖。
    assert_eq!(
        write_new_file(&path, "again").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "héllo\n");
    // 目录不存在等其他 I/O 失败原样报告。
    let missing = dir.path().join("missing").join("out.txt");
    assert_eq!(
        write_new_file(&missing, "x").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}
