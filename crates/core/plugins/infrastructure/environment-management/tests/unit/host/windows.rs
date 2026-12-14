use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use winreg::{
    RegValue,
    enums::{REG_CREATED_NEW_KEY, REG_OPTION_VOLATILE},
};

// No environment keys or setting-change broadcasts are used by these tests.
fn with_key(check: impl FnOnce(&RegKey)) {
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let result = HKCU.delete_subkey(&self.0);
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = format!(r"Software\CodeAgentEnvTest_{}_{nonce}", std::process::id());
    let (key, disposition) = HKCU
        .create_subkey_with_options_flags(
            &path,
            REG_OPTION_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
        )
        .unwrap();
    assert_eq!(disposition, REG_CREATED_NEW_KEY);
    let cleanup = Cleanup(path);
    check(&key);
    drop(key);
    drop(cleanup);
}

#[test]
fn validates_names_and_utf16_lengths_without_truncation() {
    for name in ["", "a=b", "a\0b"] {
        assert_eq!(
            validate(name, None).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    assert!(validate(&"x".repeat(MAX_NAME), None).is_ok());
    assert!(validate(&"x".repeat(MAX_NAME + 1), None).is_err());
    assert!(validate("X", Some(OsStr::new("a\0b"))).is_err());
    let limit = format!("x{}", "😀".repeat(MAX_VALUE / 2));
    assert!(validate("X", Some(OsStr::new(&limit))).is_ok());
    assert!(validate("X", Some(OsStr::new(&format!("{limit}x")))).is_err());
}

#[test]
fn registry_handles_absent_empty_unicode_and_expandable_values() {
    with_key(|key| {
        assert_eq!(query(key, "Demo").unwrap(), None);
        assert!(!update(key, "Demo", None).unwrap());
        assert!(update(key, "Demo", Some(OsStr::new(""))).unwrap());
        assert_eq!(
            query(key, "DEMO").unwrap(),
            Some((RegType::REG_SZ, OsString::new()))
        );
        assert!(!update(key, "demo", Some(OsStr::new(""))).unwrap());
        let value = OsString::from(format!("测{}", "😀".repeat(MAX_VALUE / 2)));
        assert!(update(key, "demo", Some(&value)).unwrap());
        assert_eq!(query(key, "Demo").unwrap(), Some((RegType::REG_SZ, value)));
        let mut initial = "%TEMP%".to_reg_value();
        initial.vtype = RegType::REG_EXPAND_SZ;
        key.set_raw_value("demo", &initial).unwrap();
        let literal = OsString::from(r"%TEMP%\工作区");
        assert!(update(key, "Demo", Some(&literal)).unwrap());
        assert_eq!(
            query(key, "demo").unwrap(),
            Some((RegType::REG_EXPAND_SZ, literal))
        );
        assert!(update(key, "Demo", None).unwrap());
        assert_eq!(query(key, "Demo").unwrap(), None);
    });
}

#[test]
fn refuses_to_clobber_unexpected_or_malformed_registry_values() {
    with_key(|key| {
        for (vtype, bytes) in [
            (RegType::REG_DWORD, vec![1, 0, 0, 0]),
            (RegType::REG_MULTI_SZ, vec![0, 0, 0, 0]),
            (RegType::REG_SZ, vec![0]),
            (RegType::REG_SZ, vec![0, 0, 65, 0, 0, 0]),
            (RegType::REG_SZ, vec![65; (MAX_VALUE + 2) * 2]),
        ] {
            let raw = RegValue {
                vtype,
                bytes: bytes.into(),
            };
            key.set_raw_value("Demo", &raw).unwrap();
            // Windows can supply a trailing NUL for REG_SZ. Compare the stored bytes.
            let stored = key.get_raw_value("Demo").unwrap();
            assert_eq!(
                query(key, "Demo").unwrap_err().kind(),
                ErrorKind::InvalidData
            );
            for attempt in [Some(OsStr::new("replacement")), None] {
                assert_eq!(
                    update(key, "Demo", attempt).unwrap_err().kind(),
                    ErrorKind::InvalidData
                );
            }
            let unchanged = key.get_raw_value("Demo").unwrap();
            assert_eq!(unchanged.vtype, stored.vtype);
            assert!(unchanged.bytes == stored.bytes);
        }
    });
}
