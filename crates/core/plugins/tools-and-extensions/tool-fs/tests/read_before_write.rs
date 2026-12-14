//! 套件装配下“先读后写”是硬约束：覆盖已有文件和修改文件之前，同一会话必须读过它。
#[path = "support/fixture.rs"]
mod fixture;
use codeagent_plugin_tool_fs::*;
use cordis_plugin_sdk::FiberHandle;
use fixture::*;
use serde_json::json;
use tool_execution_contracts::*;

/// 挂载完整套件，返回它的句柄。
async fn mount_suite(f: &Fixture) -> FiberHandle {
    f.context
        .plugin(
            ToolFsPlugin,
            ToolFsConfig {
                scope: f.authority.root_scope(),
                read: f.registration(),
                write: f.registration(),
                edit: f.registration(),
                read_options: ReadUtf8Options::new(f.main.clone()),
                write_options: WriteOptions::new(f.main.clone()),
                edit_options: WriteOptions::new(f.main.clone()),
                kia: f.kia.clone(),
            },
        )
        .await
        .unwrap()
}

fn text(f: &Fixture) -> std::path::PathBuf {
    f.main.join("text.txt")
}

async fn read(f: &Fixture, path: &std::path::Path) -> bool {
    let invocation = f
        .invoke(call(
            READ_TOOL_NAME,
            json!({"file_path": path.to_string_lossy()}),
        ))
        .await;
    let out = result(&invocation);
    !out.is_error
}

async fn overwrite(f: &Fixture, path: &std::path::Path) -> ToolResult {
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": path.to_string_lossy(), "content": "replaced", "overwrite": true}),
        ))
        .await;
    result(&invocation).clone()
}

async fn edit(f: &Fixture, path: &std::path::Path) -> ToolResult {
    let invocation = f
        .invoke(call(
            EDIT_TOOL_NAME,
            json!({
                "file_path": path.to_string_lossy(),
                "old_string": "original",
                "new_string": "edited"
            }),
        ))
        .await;
    result(&invocation).clone()
}

#[tokio::test]
async fn overwrite_without_a_prior_read_is_rejected() {
    let f = Fixture::new().await;
    let _owner = mount_suite(&f).await;
    f.fs.insert(text(&f), "original");
    let out = overwrite(&f, &text(&f)).await;
    assert!(out.is_error);
    assert!(
        out.content.contains("has not been read in this session"),
        "{}",
        out.content
    );
    assert_eq!(f.fs.text(&text(&f)), "original", "the file is untouched");
    f.close().await;
}

#[tokio::test]
async fn edit_without_a_prior_read_is_rejected() {
    let f = Fixture::new().await;
    let _owner = mount_suite(&f).await;
    f.fs.insert(text(&f), "original");
    let out = edit(&f, &text(&f)).await;
    assert!(out.is_error);
    assert!(
        out.content.contains("has not been read in this session"),
        "{}",
        out.content
    );
    assert_eq!(f.fs.text(&text(&f)), "original", "the file is untouched");
    f.close().await;
}

#[tokio::test]
async fn a_prior_read_unlocks_overwrite_and_edit() {
    let f = Fixture::new().await;
    let _owner = mount_suite(&f).await;
    f.fs.insert(text(&f), "original");
    assert!(read(&f, &text(&f)).await);
    let out = overwrite(&f, &text(&f)).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(f.fs.text(&text(&f)), "replaced");

    // 一次读取满足后续多次修改：Write 改变了版本，Edit 仍然可以继续。
    f.fs.insert(text(&f), "original");
    let out = edit(&f, &text(&f)).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(f.fs.text(&text(&f)), "edited");
    f.close().await;
}

#[tokio::test]
async fn creating_a_new_file_needs_no_prior_read() {
    let f = Fixture::new().await;
    let _owner = mount_suite(&f).await;
    let invocation = f
        .invoke(call(
            WRITE_TOOL_NAME,
            json!({"file_path": text(&f).to_string_lossy(), "content": "created"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(f.fs.text(&text(&f)), "created");
    f.close().await;
}

#[tokio::test]
async fn a_partial_read_also_unlocks_editing() {
    let f = Fixture::new().await;
    let _owner = mount_suite(&f).await;
    f.fs.insert(text(&f), "original\nsecond\n");
    let invocation = f
        .invoke(call(
            READ_TOOL_NAME,
            json!({"file_path": text(&f).to_string_lossy(), "limit": 1}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{}", out.content);
    let out = edit(&f, &text(&f)).await;
    assert!(!out.is_error, "{}", out.content);
    f.close().await;
}
