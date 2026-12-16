use std::{env, fs, io, path::Path};

use super::{LocalCoreMode, local_mode, tui_executable};

#[test]
fn standalone_is_a_launcher_option_and_the_literal_separator_preserves_prompts() {
    let args = ["--standalone", "-c", "--", "--standalone"].map(std::ffi::OsString::from);
    let (mode, forwarded) = local_mode(&args);
    assert_eq!(mode, LocalCoreMode::Standalone);
    assert_eq!(
        forwarded,
        ["-c", "--", "--standalone"].map(std::ffi::OsString::from)
    );
    let (mode, forwarded) = local_mode(&args[2..]);
    assert_eq!(mode, LocalCoreMode::Shared);
    assert_eq!(forwarded, args[2..]);
    let args = ["--agent", "--standalone"].map(std::ffi::OsString::from);
    let (mode, forwarded) = local_mode(&args);
    assert_eq!(mode, LocalCoreMode::Shared);
    assert_eq!(forwarded, args);
}

#[test]
fn configured_and_default_paths_reject_a_hard_link_to_the_launcher() {
    let directory = tempfile::tempdir().unwrap();
    let launcher = directory.path().join("codeagent.exe");
    let tui_dir = directory.path().join("tui");
    fs::create_dir(&tui_dir).unwrap();
    let tui = tui_dir.join(format!("codeagent-tui{}", env::consts::EXE_SUFFIX));
    fs::write(&launcher, b"fixture").unwrap();
    fs::hard_link(&launcher, &tui).unwrap();

    assert_rejected(&launcher, None);
    assert_rejected(&launcher, Some(&tui));
    assert_rejected(&launcher, Some(&launcher));

    fs::remove_file(&tui).unwrap();
    fs::write(&tui, b"fixture").unwrap();
    assert_eq!(tui_executable(&launcher, None).unwrap(), tui);
    assert_eq!(
        tui_executable(&launcher, Some(tui.clone().into_os_string())).unwrap(),
        tui
    );
}

#[cfg(any(unix, windows))]
#[test]
fn configured_path_rejects_a_symlink_to_the_launcher() {
    let directory = tempfile::tempdir().unwrap();
    let launcher = directory.path().join("codeagent");
    let tui = directory
        .path()
        .join(format!("codeagent-tui{}", env::consts::EXE_SUFFIX));
    fs::write(&launcher, b"fixture").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&launcher, &tui).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(&launcher, &tui) {
        // Windows can require a privilege to create file symlinks.
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        assert_eq!(error.raw_os_error(), Some(ERROR_PRIVILEGE_NOT_HELD));
        return;
    }

    assert_rejected(&launcher, Some(&tui));
}

#[cfg(unix)]
#[test]
fn configured_and_default_paths_accept_an_execute_only_tui() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let launcher = directory.path().join("codeagent");
    let tui_dir = directory.path().join("tui");
    fs::create_dir(&tui_dir).unwrap();
    let tui = tui_dir.join("codeagent-tui");
    fs::write(&launcher, b"launcher fixture").unwrap();
    fs::write(&tui, b"tui fixture").unwrap();
    fs::set_permissions(&tui, fs::Permissions::from_mode(0o111)).unwrap();

    assert_eq!(tui_executable(&launcher, None).unwrap(), tui);
    assert_eq!(
        tui_executable(&launcher, Some(tui.clone().into_os_string())).unwrap(),
        tui
    );
}

#[cfg(windows)]
#[test]
fn extensionless_path_checks_the_exe_windows_will_launch() {
    let directory = tempfile::tempdir().unwrap();
    let launcher = directory.path().join("codeagent.exe");
    let path = directory.path().join("configured-tui");
    fs::write(&launcher, b"launcher fixture").unwrap();
    fs::write(&path, b"other file").unwrap();
    fs::hard_link(&launcher, path.with_extension("exe")).unwrap();

    assert_rejected(&launcher, Some(&path));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_child_can_finish_cleanup_during_the_shutdown_grace() {
    use std::time::Duration;

    const MARKER_ENV: &str = "CODEAGENT_TEST_TUI_CLEANUP_MARKER";
    if let Some(marker) = env::var_os(MARKER_ENV) {
        let mut stop = tokio::signal::windows::ctrl_break().unwrap();
        fs::write(Path::new(&marker).with_extension("ready"), "ready").unwrap();
        tokio::time::timeout(Duration::from_secs(15), stop.recv())
            .await
            .unwrap()
            .unwrap();
        fs::write(marker, "restored").unwrap();
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("restored");
    // A noninteractive Windows runner may start without a console. Give the
    // parent and child a console to share so the real targeted event is exercised.
    let mut pids = [0];
    unsafe {
        use windows_sys::Win32::System::Console::{AllocConsole, GetConsoleProcessList};
        if GetConsoleProcessList(pids.as_mut_ptr(), 1) == 0 {
            assert_ne!(AllocConsole(), 0, "{}", io::Error::last_os_error());
        }
    }
    let mut command = tokio::process::Command::new(env::current_exe().unwrap());
    super::windows_console::prepare(&mut command);
    let mut child = command
        .args([
            "--exact",
            "plugin::tests::windows_child_can_finish_cleanup_during_the_shutdown_grace",
        ])
        .env(MARKER_ENV, &marker)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while !marker.with_extension("ready").is_file() {
            assert!(child.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    super::stop_child(&mut child).await.unwrap();
    assert!(child.wait().await.unwrap().success());
    assert_eq!(fs::read_to_string(marker).unwrap(), "restored");
}

fn assert_rejected(launcher: &Path, configured: Option<&Path>) {
    let configured = configured.map(|path| path.as_os_str().to_os_string());
    let error = tui_executable(launcher, configured).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        "TUI executable points to the CodeAgent launcher"
    );
}

#[test]
fn named_worktree_owns_local_directory_and_requires_fresh_session() {
    use super::launcher_args;
    for argv in [
        ["--standalone", "-w", "red"],
        ["--worktree", "red", "--standalone"],
    ] {
        let (mode, name, rest) = launcher_args(&argv.map(std::ffi::OsString::from)).unwrap();
        assert_eq!(mode, LocalCoreMode::Standalone);
        assert_eq!(name.as_deref(), Some("red"));
        assert!(rest.is_empty());
    }
    for option in [
        "-Cother",
        "--directory",
        "--server-dir=other",
        "--resume-session-id",
        "-rabc",
        "--session-id",
        "--fork-session",
        "--worktree",
        "-w",
    ] {
        let argv = ["-w", "blue", option].map(std::ffi::OsString::from);
        assert!(launcher_args(&argv).is_err(), "{option}");
    }
    let argv = ["--worktree=red", "--", "-w", "--directory"].map(std::ffi::OsString::from);
    let (_, name, rest) = launcher_args(&argv).unwrap();
    assert_eq!(name.as_deref(), Some("red"));
    assert_eq!(rest, argv[1..]);
}
