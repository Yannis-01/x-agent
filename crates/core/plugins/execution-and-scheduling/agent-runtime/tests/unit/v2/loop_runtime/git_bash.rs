use super::execute;
use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use core_contracts::CancellationToken;
use serde_json::json;
use std::{fs, path::Path};

async fn run(command: &str) -> String {
    let result = execute(&json!({ "command": command }), &CancellationToken::new()).await;
    let ToolResult::Completed(output) = result else {
        panic!("Git Bash should complete successfully: {result:?}");
    };
    output
}

fn bash_path(path: &Path) -> String {
    let path = path.to_str().expect("test path must be UTF-8");
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    format!("'{}'", path.replace('\'', "'\\''"))
}

#[tokio::test]
async fn echo_returns_stdout() {
    assert_eq!(
        run("echo 'hello from Git Bash'").await,
        "hello from Git Bash\n"
    );
}

#[tokio::test]
async fn cat_reads_an_existing_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("read me.txt");
    fs::write(&file, "first line\nsecond line\n").unwrap();

    let output = run(&format!("cat -- {}", bash_path(&file))).await;

    assert_eq!(output, "first line\nsecond line\n");
}

#[tokio::test]
async fn redirection_overwrites_an_existing_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("write me.txt");
    fs::write(&file, "original content\n").unwrap();

    let output = run(&format!("printf '%s\\n' updated > {}", bash_path(&file))).await;

    assert!(output.is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "updated\n");
}

#[tokio::test]
async fn touch_creates_an_empty_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("create me.txt");

    let output = run(&format!("touch -- {}", bash_path(&file))).await;

    assert!(output.is_empty());
    assert_eq!(fs::read(&file).unwrap(), b"");
}
