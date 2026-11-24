use super::*;

// RFC 8032 测试向量仅用于校验发行配置格式。
const PUBLIC_KEY: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";

#[test]
fn release_keys_load_only_declared_ids() {
    assert!(!parse_keys("[]").unwrap().contains("release"));
    let keys = parse_keys(&format!(
        r#"[{{"key_id":"release","public_key_hex":"{PUBLIC_KEY}"}}]"#
    ))
    .unwrap();
    assert!(keys.contains("release"));
    assert!(!keys.contains("other"));
}

#[test]
fn malformed_release_keys_fail_closed() {
    let entry = format!(r#"{{"key_id":"release","public_key_hex":"{PUBLIC_KEY}"}}"#);
    for json in [
        String::new(),
        format!("[{entry},{entry}]"),
        format!(
            r#"[{{"key_id":"release","public_key_hex":"{PUBLIC_KEY}","allow_unsigned":true}}]"#
        ),
        format!("[{}]", entry.replace("release", " ")),
        format!(r#"[{entry},{{"key_id":"other","public_key_hex":"00"}}]"#),
    ] {
        assert_eq!(
            parse_keys(&json).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
