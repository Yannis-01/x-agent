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

#[test]
fn agent_names_are_lowercase_words_joined_by_hyphens() {
    assert!(validate_agent_name("code-reviewer").is_ok());
    assert!(validate_agent_name("reviewer2").is_ok());
    // 内置子代理的标识（`Explore`、`Plan`）带大写字母，只作为常量存在；
    // 文件里的名称不接受大写。
    for rejected in [
        "Explore",
        "code_review",
        "code reviewer",
        "-reviewer",
        "reviewer-",
        "../agents",
        "",
    ] {
        assert!(validate_agent_name(rejected).is_err(), "{rejected:?}");
    }
    assert!(validate_agent_name(&"a".repeat(64)).is_ok());
    assert!(validate_agent_name(&"a".repeat(65)).is_err());
}
