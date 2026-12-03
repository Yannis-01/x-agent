use super::*;
use std::{
    os::unix::{ffi::OsStrExt, fs::symlink},
    process::Command,
};

#[test]
fn executable_resolution_and_validation_preserve_a_symlink_invocation_name() {
    let directory = tempfile::tempdir().unwrap();
    let entry = directory.path().join("sh");
    symlink("/bin/sh", &entry).unwrap();
    let environment = SubprocessEnvironment::from([(
        "PATH".into(),
        Some(directory.path().as_os_str().to_os_string()),
    )]);
    let resolved = LocalSubprocessExecutor::resolve_sync(OsStr::new("sh"), &environment).unwrap();
    let program = LocalSubprocessExecutor::invocation_program(&resolved).unwrap();
    let output = Command::new(&program)
        .args(["-c", "printf '%s' \"$0\""])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.stdout,
        entry.as_os_str().as_bytes(),
        "argv[0] is the invocation entry, including a shell/multicall symlink"
    );
}

#[test]
fn busybox_applet_entrypoints_sharing_one_image_keep_distinct_invocation_paths() {
    let image = Path::new("/bin/busybox");
    if !image.is_file() {
        eprintln!("SKIP BusyBox applet fixture: /bin/busybox is not installed");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let shell = directory.path().join("sh");
    let truth = directory.path().join("true");
    symlink(image, &shell).unwrap();
    symlink(image, &truth).unwrap();
    assert_eq!(
        fs::canonicalize(&shell).unwrap(),
        fs::canonicalize(&truth).unwrap()
    );
    let environment = SubprocessEnvironment::from([(
        "PATH".into(),
        Some(directory.path().as_os_str().to_os_string()),
    )]);
    let shell = LocalSubprocessExecutor::resolve_sync(OsStr::new("sh"), &environment).unwrap();
    let truth = LocalSubprocessExecutor::resolve_sync(OsStr::new("true"), &environment).unwrap();
    assert_ne!(
        shell, truth,
        "a canonical image cannot stand in for multiple applet entrypoints"
    );
    let output = Command::new(LocalSubprocessExecutor::invocation_program(&shell).unwrap())
        .args(["-c", "printf applet-shell"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"applet-shell");
    assert!(
        Command::new(LocalSubprocessExecutor::invocation_program(&truth).unwrap())
            .status()
            .unwrap()
            .success()
    );
}
