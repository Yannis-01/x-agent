use super::*;

#[test]
fn sanitize_path_keeps_alnum_underscore_dash_and_replaces_the_rest() {
    assert_eq!(sanitize_path(Path::new(r"D:\Files\x.y")), "D--Files-x-y");
    assert_eq!(sanitize_path(Path::new("/a b/../c")), "-a-b----c");
    assert_eq!(sanitize_path(Path::new("")), "-");
}

#[test]
fn session_project_dir_is_config_home_projects_sanitized_cwd() {
    let config = SessionConfig {
        config_home: Path::new("/home/u/.codeagent-config").into(),
        ..SessionConfig::default()
    };
    assert_eq!(
        config.session_project_dir(Path::new("/w/p")),
        Path::new("/home/u/.codeagent-config/projects/-w-p")
    );
}

#[test]
fn idle_timeout_env_is_clamped_to_the_design_range() {
    assert_eq!(
        parse_idle_timeout_ms(Some("5000")),
        Duration::from_millis(5_000)
    );
    for raw in ["999", "86400001", "abc"] {
        assert_eq!(
            parse_idle_timeout_ms(Some(raw)),
            Duration::from_millis(DEFAULT_IDLE_TIMEOUT_MS)
        );
    }
    assert_eq!(
        parse_idle_timeout_ms(None),
        Duration::from_millis(DEFAULT_IDLE_TIMEOUT_MS)
    );
}
