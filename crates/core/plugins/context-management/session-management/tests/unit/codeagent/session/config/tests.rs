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
