use super::*;

#[test]
fn rejects_escaping_or_invalid_names() {
    assert!(validate_skill_name("safe-edit").is_ok());
    assert!(validate_skill_name("plugin:skill").is_ok());
    assert!(validate_skill_name("../escape").is_err());
    assert!(validate_skill_name("a/b").is_err());
    assert!(validate_skill_name("").is_err());
    assert!(validate_command_name("ns:cmd").is_ok());
    assert!(validate_command_name("bad name").is_err());
}
