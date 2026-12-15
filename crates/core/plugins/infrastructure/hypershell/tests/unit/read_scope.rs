use super::extra_readable_roots;
use sandbox_execution_contracts::SandboxRunRequest;
use std::{ffi::OsString, path::PathBuf};

fn request() -> SandboxRunRequest {
    let root = std::env::current_dir().unwrap();
    SandboxRunRequest {
        tool: sandbox_execution_contracts::CommandTool::PowerShell,
        argv: vec![root.join("tools").join("shell").into_os_string()],
        cwd: root.clone(),
        env: [(
            OsString::from("PATH"),
            Some(
                std::env::join_paths([root.join("bin"), PathBuf::from("relative")])
                    .unwrap()
                    ,
            ),
        )]
        .into_iter()
        .collect(),
        stdin: None,
        timeout: None,
        max_output_bytes: 1,
        restrictions: Default::default(),
        cancellation: core_contracts::CancellationToken::new(),
        audit_log_directory: None,
    background: false,
    }
}

#[test]
fn roots_are_the_interpreter_directory_and_every_path_entry() {
    let root = std::env::current_dir().unwrap();
    let roots = extra_readable_roots(&request());
    assert!(roots.contains(&root.join("tools")));
    assert!(roots.contains(&root.join("bin")));
    // A relative PATH entry is resolved against the command's directory.
    assert!(roots.contains(&root.join("relative")));
    assert!(roots.is_sorted());
    assert_eq!(roots.len(), 3);
}

#[test]
fn a_request_without_path_only_needs_the_interpreter_directory() {
    let mut request = request();
    request.env.clear();
    let roots = extra_readable_roots(&request);
    assert_eq!(roots, vec![std::env::current_dir().unwrap().join("tools")]);
}
