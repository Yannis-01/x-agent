use super::*;
use std::fs::{self, File, FileTimes};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 固定的 UUID v4 形状会话 ID，测试中统一使用。
const SESSION_ID: &str = "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6b";

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

/// 创建空文件（含父目录）并把 mtime 固定为 `modified`，不依赖文件系统时钟精度。
fn touch(path: &Path, modified: SystemTime) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = File::create(path).unwrap();
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    path.to_path_buf()
}

/// 直接按设计稿拼出 `{config_home}/projects/{project}/{session_id}.v2.jsonl`，不经过被测代码。
fn session_file_in(config_home: &Path, project: &str, session_id: &str) -> PathBuf {
    config_home
        .join("projects")
        .join(project)
        .join(format!("{session_id}.v2.jsonl"))
}

/// 断言结果是 `BackendUnavailable` 且 `session_id` 原样回传。
fn assert_unavailable(result: Result<(), TranscriptError>, session_id: &str) {
    match result {
        Err(TranscriptError::BackendUnavailable { session_id: actual }) => {
            assert_eq!(actual, session_id)
        }
        other => panic!("expected BackendUnavailable for {session_id:?}, got {other:?}"),
    }
}

#[test]
fn sanitize_path_replaces_separators_colons_and_dots() {
    assert_eq!(sanitize_path(Path::new(r"D:\Files\x.y")), "D--Files-x-y");
    assert_eq!(sanitize_path(Path::new("/a b/c-d_e")), "-a-b-c-d_e");
}

#[test]
fn sanitize_path_maps_empty_path_to_single_dash() {
    assert_eq!(sanitize_path(Path::new("")), "-");
}

#[test]
fn validate_session_id_accepts_uuid_shape_case_insensitive() {
    for session_id in [
        "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6b",
        "3F2B8C1E-9A4D-4E6F-8A7B-1C2D3E4F5A6B",
        "3f2b8c1e-9A4d-4e6F-8a7B-1c2d3e4f5A6b",
        // 只校验形状：版本位与变体位不限于 v4。
        "ffffffff-ffff-1fff-bfff-ffffffffffff",
    ] {
        assert!(
            validate_session_id(&SessionId::from(session_id)).is_ok(),
            "{session_id} should pass"
        );
    }
}

#[test]
fn validate_session_id_rejects_non_uuid_and_traversal() {
    for session_id in [
        "session",
        "../x",
        "../../etc/passwd",
        "",
        // 形状近似但不是 8-4-4-4-12 十六进制。
        "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6",   // 少一位
        "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6bb", // 多一位
        "3f2b8c1e_9a4d-4e6f-8a7b-1c2d3e4f5a6b",  // 分隔符位置错误
        "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6g",  // 非十六进制字符
        // 旧版生成器产出的 `session-<毫秒>-<后缀>` 不再是合法会话 ID。
        "session-1764672000000-a1b2c3",
    ] {
        assert_unavailable(
            validate_session_id(&SessionId::from(session_id)),
            session_id,
        );
    }
}

#[test]
fn validate_agent_id_accepts_hex_and_dashes_only() {
    for agent_id in ["a1b2-", "ABCDEF0123456789", "-"] {
        assert!(
            validate_agent_id(agent_id).is_ok(),
            "{agent_id:?} should pass"
        );
    }
    for agent_id in ["a/b", "..", "", "a b", "agent_1", "a..b"] {
        match validate_agent_id(agent_id) {
            Err(TranscriptError::BackendError { session_id, reason }) => {
                assert_eq!(session_id, "");
                assert_eq!(reason, format!("invalid agent id: {agent_id}"));
            }
            other => panic!("expected BackendError for {agent_id:?}, got {other:?}"),
        }
    }
}

#[test]
fn session_file_and_agent_file_follow_design_layout() {
    let config_home = Path::new("/home/me/.codeagent");
    let layout = Layout::new(config_home);
    let projects_root = config_home.join("projects");
    assert_eq!(layout.projects_root(), projects_root);

    let cwd = Path::new(r"D:\Files\x.y");
    let project_dir = projects_root.join("D--Files-x-y");
    assert_eq!(layout.project_dir(cwd), project_dir);
    assert_eq!(
        layout.session_file(cwd, SESSION_ID),
        project_dir.join(format!("{SESSION_ID}.v2.jsonl"))
    );
    assert_eq!(
        layout.session_dir(cwd, SESSION_ID),
        project_dir.join(SESSION_ID)
    );
    assert_eq!(
        layout.agent_file(cwd, SESSION_ID, "a1b2-"),
        project_dir
            .join(SESSION_ID)
            .join("subagents")
            .join("agent-a1b2-.v2.jsonl")
    );
    // 子代理**会话**的主转录：父会话目录 + 子会话 ID 作文件名。
    assert_eq!(
        layout.agent_session_file(cwd, SESSION_ID, "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f"),
        project_dir
            .join(SESSION_ID)
            .join("subagents")
            .join("agent-7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f.v2.jsonl")
    );
}

#[test]
fn find_session_file_scans_all_project_dirs_and_prefers_newest() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    assert_eq!(layout.find_session_file(SESSION_ID), None);

    let lexicographically_last = touch(
        &session_file_in(config_home.path(), "bbb-old", SESSION_ID),
        at(1_700_000_000),
    );
    let newer = touch(
        &session_file_in(config_home.path(), "aaa-new", SESSION_ID),
        at(1_700_000_100),
    );
    // 取 mtime 最新者，而不是字母序靠后者。
    assert_eq!(layout.find_session_file(SESSION_ID), Some(newer));

    // 另一份更新后改选它。
    touch(&lexicographically_last, at(1_700_000_200));
    assert_eq!(
        layout.find_session_file(SESSION_ID),
        Some(lexicographically_last)
    );

    // 只匹配精确的会话 ID。
    assert_eq!(
        layout.find_session_file("00000000-0000-4000-8000-000000000000"),
        None
    );
}

#[test]
fn find_session_file_breaks_mtime_ties_by_alphabetical_order() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    touch(
        &session_file_in(config_home.path(), "aaa", SESSION_ID),
        at(1_700_000_000),
    );
    let lexicographically_last = touch(
        &session_file_in(config_home.path(), "bbb", SESSION_ID),
        at(1_700_000_000),
    );
    assert_eq!(
        layout.find_session_file(SESSION_ID),
        Some(lexicographically_last)
    );
}

#[test]
fn find_agent_file_locates_nested_agent_transcript() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let agent_file = |project: &str| {
        config_home
            .path()
            .join("projects")
            .join(project)
            .join(SESSION_ID)
            .join("subagents")
            .join("agent-a1b2-.v2.jsonl")
    };

    assert_eq!(layout.find_agent_file(SESSION_ID, "a1b2-"), None);
    let older = touch(&agent_file("D--work"), at(1_700_000_000));
    assert_eq!(
        layout.find_agent_file(SESSION_ID, "a1b2-"),
        Some(older.clone())
    );
    // 只匹配精确的代理 ID。
    assert_eq!(layout.find_agent_file(SESSION_ID, "ff00"), None);

    // 多个项目目录命中时与会话文件规则一致：取 mtime 最新者。
    let newer = touch(&agent_file("C--other"), at(1_700_000_100));
    assert_eq!(layout.find_agent_file(SESSION_ID, "a1b2-"), Some(newer));
}

#[test]
fn finders_return_none_when_projects_root_is_missing() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    assert_eq!(layout.find_session_file(SESSION_ID), None);
    assert_eq!(layout.find_agent_file(SESSION_ID, "a1b2-"), None);
    assert!(layout.project_dirs().is_empty());
}

#[test]
fn project_dirs_lists_only_first_level_directories_sorted() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let projects_root = config_home.path().join("projects");

    fs::create_dir_all(projects_root.join("bbb")).unwrap();
    fs::create_dir_all(projects_root.join("aaa").join("nested")).unwrap();
    fs::write(projects_root.join("ccc"), b"plain file").unwrap();
    // 非目录条目与二级目录都不算项目目录；结果按字母序。
    assert_eq!(
        layout.project_dirs(),
        vec![projects_root.join("aaa"), projects_root.join("bbb")]
    );
}

#[test]
fn list_session_ids_covers_main_files_and_agent_form_directories() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let projects_root = config_home.path().join("projects");
    // 主转录：文件名即会话 ID。
    let main = touch(
        &session_file_in(config_home.path(), "p1", SESSION_ID),
        at(10),
    );
    assert!(main.exists());
    // 子代理形态：会话 ID 是会话目录名，转录在它的 subagents/ 下。
    let agent_form = "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f";
    let agent_file = touch(
        &projects_root
            .join("p1")
            .join(agent_form)
            .join("subagents")
            .join("agent-0a0b1c.v2.jsonl"),
        at(20),
    );
    assert!(agent_file.exists());
    // 另一个项目目录里的同名主转录只算一次。
    touch(
        &session_file_in(config_home.path(), "p2", SESSION_ID),
        at(30),
    );
    // 非转录文件与目录不进入结果。
    fs::write(projects_root.join("p1").join("notes.txt"), b"x").unwrap();

    assert_eq!(
        layout.list_session_ids(),
        vec![
            "0a0b1c".to_owned(),
            "3f2b8c1e-9a4d-4e6f-8a7b-1c2d3e4f5a6b".to_owned(),
            "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f".to_owned(),
        ],
        "主转录、子代理形态的会话目录名与 subagents 下的文件名都枚举，且去重、按字母序"
    );
}

#[test]
fn find_session_agent_file_matches_the_exact_session_id_under_a_parent_directory() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    let child = "7c1d2e3f-4a5b-4c6d-8e9f-0a1b2c3d4e5f";
    let subagents = |parent: &str| {
        config_home
            .path()
            .join("projects")
            .join("D--work")
            .join(parent)
            .join("subagents")
    };

    assert_eq!(layout.find_session_agent_file(child), None);
    // 新形态：文件挂在父会话目录下，文件名是子会话 ID。
    let parent = "11111111-1111-4111-8111-111111111111";
    let exact = touch(
        &subagents(parent).join(format!("agent-{child}.v2.jsonl")),
        at(10),
    );
    // 兄弟文件（父会话自己派生的另一个子代理）不得被当成这个会话的转录。
    let sibling = touch(&subagents(parent).join("agent-999999.v2.jsonl"), at(20));
    assert!(sibling.exists());
    assert_eq!(layout.find_session_agent_file(child), Some(exact));
}

#[test]
fn find_session_agent_file_keeps_the_legacy_own_directory_form() {
    let config_home = tempfile::tempdir().unwrap();
    let layout = Layout::new(config_home.path());
    // 旧形态：`{session_id}/subagents/agent-{agent_id}.v2.jsonl`。
    let legacy = touch(
        &config_home
            .path()
            .join("projects")
            .join("D--work")
            .join(SESSION_ID)
            .join("subagents")
            .join("agent-a1b2-.v2.jsonl"),
        at(10),
    );
    assert_eq!(layout.find_session_agent_file(SESSION_ID), Some(legacy));
}
