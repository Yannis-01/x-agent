use super::*;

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
fn explicit_filename_carries_exactly_one_txt_suffix() {
    assert_eq!(explicit_filename("out").unwrap(), "out.txt");
    assert_eq!(explicit_filename("notes.txt").unwrap(), "notes.txt");
}

#[test]
fn explicit_filename_accepts_only_a_single_normal_component() {
    assert_eq!(explicit_filename("out").unwrap(), "out.txt");
    assert_eq!(explicit_filename("notes.txt").unwrap(), "notes.txt");
    // 空串、`.`、`..`、带分隔符与含控制字符的名字都不是纯文件名。
    for rejected in [
        "",
        ".",
        "..",
        "../escape.txt",
        "sub/out.txt",
        "/abs.txt",
        "tab\there.txt",
    ] {
        assert!(
            matches!(
                explicit_filename(rejected),
                Err(ExportError::InvalidInput(_))
            ),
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
            matches!(
                explicit_filename(rejected),
                Err(ExportError::InvalidInput(_))
            ),
            "{rejected:?}"
        );
    }
}

#[test]
fn explicit_filename_rejects_windows_reserved_device_names() {
    // 设备名不区分大小写，带任意后缀时同样命中。
    for rejected in [
        "CON",
        "nul.txt",
        "Aux.txt",
        "com1",
        "LPT9.txt",
        "con.out.txt",
    ] {
        assert!(
            matches!(
                explicit_filename(rejected),
                Err(ExportError::InvalidInput(_))
            ),
            "{rejected:?}"
        );
    }
    // 只是前缀相同的普通名字不受影响。
    assert_eq!(explicit_filename("console.txt").unwrap(), "console.txt");
    assert_eq!(explicit_filename("com10").unwrap(), "com10.txt");
}

#[test]
fn title_filename_falls_back_when_the_title_is_a_reserved_device_name() {
    assert_eq!(title_filename("Fix login"), "Fix login.txt");
    assert_eq!(title_filename("??"), "session.txt");
    // 标题恰好是设备名时不能照抄，否则在 Windows 上会写到设备而不是文件。
    assert_eq!(title_filename("nul"), "session.txt");
}
