//! 从一次工具调用里取出被操作的文件。

use super::*;
use serde_json::json;
use std::path::Path;

#[test]
fn only_the_file_tools_report_a_path() {
    let arguments = json!({ "file_path": "C:/work/src/main.rs" });
    for tool in FILE_TOOLS {
        assert_eq!(
            file_path(tool, None, &arguments).as_deref(),
            Some(Path::new("C:/work/src/main.rs")),
            "{tool} reads or writes a file"
        );
    }
    assert_eq!(
        file_path("read", None, &arguments).as_deref(),
        Some(Path::new("C:/work/src/main.rs"))
    );
    for tool in ["Bash", "Grep", "Skill", "AskUserQuestion"] {
        assert_eq!(
            file_path(tool, None, &arguments),
            None,
            "{tool} does not touch one file"
        );
    }
}

#[test]
fn the_path_declared_by_the_tool_wins_over_the_argument() {
    let arguments = json!({ "file_path": "relative/main.rs" });
    assert_eq!(
        file_path("Read", Some("C:/work/src/main.rs"), &arguments).as_deref(),
        Some(Path::new("C:/work/src/main.rs"))
    );
}

#[test]
fn a_call_without_a_usable_path_reports_none() {
    for arguments in [
        json!({}),
        json!({ "file_path": "" }),
        json!({ "file_path": 7_i32 }),
        json!({ "command": "ls" }),
    ] {
        assert_eq!(file_path("Write", None, &arguments), None, "{arguments}");
    }
    assert_eq!(file_path("Edit", Some(""), &json!({})), None);
}
