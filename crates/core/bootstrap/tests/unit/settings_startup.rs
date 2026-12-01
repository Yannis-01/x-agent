use super::*;

#[test]
fn child_handoff_uses_a_fresh_opaque_name_and_removes_it_after_use() {
    let input = serde_json::from_str(r#"{"sample":"value"}"#).unwrap();
    let mut command = Command::new("codeagent-server");
    let first = ChildSettingsFile::attach(&mut command, Some(&input)).unwrap();
    let second = ChildSettingsFile::attach(&mut command, Some(&input)).unwrap();
    let first_path = first.path().unwrap().to_owned();
    assert_ne!(first_path, second.path().unwrap());
    let name = first_path.file_name().unwrap().to_str().unwrap();
    let random = name.strip_prefix("codeagent-settings-").unwrap();
    assert_eq!(random.len(), 24);
    assert!(random.bytes().all(|b| b.is_ascii_alphanumeric()));
    assert_eq!(read_flag(&first_path).unwrap(), input);
    drop(first);
    assert!(!first_path.exists());
    assert!(second.path().unwrap().is_file());
}
