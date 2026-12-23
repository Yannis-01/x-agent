//! 添加结果的写入位置（`writeLocation`）：项目本地级的服务器保存在用户级状态文件的
//! `projects["<目录键>"]` 之下，位置里带上这个目录键，与同在一个文件里的用户级服务器
//! 区分（问题 #139）。

use super::write_location;

#[test]
fn a_server_of_another_scope_reports_the_file_it_was_written_to() {
    assert_eq!(
        write_location(Some("D:/home/.cac.json"), None).as_deref(),
        Some("D:/home/.cac.json")
    );
    assert_eq!(
        write_location(Some("D:/work/.mcp.json"), None).as_deref(),
        Some("D:/work/.mcp.json")
    );
}

#[test]
fn a_local_server_reports_the_file_and_the_project_entry_inside_it() {
    // ` -> ` 之前是写入的文件，之后是文件里保存这台服务器的位置。
    assert_eq!(
        write_location(
            Some("D:/home/.cac.json"),
            Some("D:/work/project".to_owned())
        )
        .as_deref(),
        Some("D:/home/.cac.json -> projects[\"D:/work/project\"]")
    );
}

#[test]
fn without_a_file_there_is_nothing_to_report() {
    assert_eq!(
        write_location(None, Some("D:/work/project".to_owned())),
        None
    );
    assert_eq!(write_location(None, None), None);
}
