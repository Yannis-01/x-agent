//! 会话 ID 的文件名安全性校验：只拦不能当文件名的输入，不约束形状。

use super::*;

fn accepts(value: &str) -> bool {
    validate_session_id(&SessionId::new(value)).is_ok()
}

#[test]
fn any_file_name_shaped_id_is_accepted() {
    for value in [
        // 默认生成的 UUID 形态仍然接受。
        "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6b",
        "3F2B8C1E-9A4D-4E6F-8A7B-1C2D3E4F5A6B",
        // 任意字符串都可以当 ID：短名、带空格、带点、非 ASCII、旧版时间戳形态。
        "session",
        "my session",
        "release-2026.12.18",
        "会话一号",
        "session-1764672000000-a1b2c3",
        ".hidden",
        "-",
    ] {
        assert!(accepts(value), "{value:?} should be accepted");
    }
}

#[test]
fn traversal_and_separator_ids_are_rejected() {
    for value in [
        "",
        ".",
        "..",
        "../x",
        "../../etc/passwd",
        "a/b",
        r"a\b",
        "subagents/../../x",
    ] {
        assert!(!accepts(value), "{value:?} should be rejected");
    }
}

#[test]
fn windows_unusable_names_are_rejected() {
    for value in [
        // 保留字符。
        "a:b",
        "a<b",
        "a>b",
        "a\"b",
        "a|b",
        "a?b",
        "a*b",
        // 结尾的空格与点会被 Windows 吞掉，落盘后对不上原 ID。
        "trailing ",
        "trailing.",
        // 保留设备名，带扩展名同样不可用。
        "CON",
        "con",
        "Con.txt",
        "PRN",
        "AUX",
        "NUL",
        "COM1",
        "com9",
        "LPT1.txt",
        // 控制字符。
        "a\u{7}b",
        "a\nb",
    ] {
        assert!(!accepts(value), "{value:?} should be rejected");
    }
}

#[test]
fn ids_longer_than_the_file_stem_budget_are_rejected() {
    let longest = "a".repeat(SESSION_ID_MAX_BYTES);
    assert!(accepts(&longest), "the limit itself is still usable");
    let too_long = "a".repeat(SESSION_ID_MAX_BYTES + 1_usize);
    assert!(!accepts(&too_long), "one byte over the limit is rejected");
}
