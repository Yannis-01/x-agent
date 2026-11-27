//! 验证原生退出信号进入正常排空，并写入终止状态。

#![cfg(any(unix, windows))]

use core_bootstrap::{ReasonCode, StatusFile};
use std::{
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct TestServer(Child);

impl Drop for TestServer {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[test]
fn native_exit_signal_publishes_stopped_and_returns_success() {
    #[cfg(windows)]
    if !has_console() {
        // 脱离控制台的测试进程无法投递控制台事件，接入控制台的运行器执行真实分发。
        eprintln!("Windows console is not attached; CTRL_BREAK subprocess test skipped");
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let status_file = StatusFile::new(directory.path());
    let mut command = Command::new(env!("CARGO_BIN_EXE_codeagent-server"));
    command
        .arg("--data-dir")
        .arg(directory.path())
        .args(["--bind", "127.0.0.1:0"])
        .env("CODEAGENT_BEARER_TOKEN", "shutdown-test-fixture")
        .env_remove("CODEAGENT_CHECKPOINT_SEAL_KEY")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    let mut server = TestServer(command.spawn().unwrap());

    poll_until(|| {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "service exited before Ready"
        );
        status_file
            .read()
            .unwrap()
            .is_some_and(|state| matches!(state.reason_code, ReasonCode::Ready))
    });

    send_exit_signal(server.0.id());
    poll_until(|| {
        let Some(exit) = server.0.try_wait().unwrap() else {
            return false;
        };
        assert!(exit.success(), "service did not exit gracefully: {exit}");
        true
    });
    assert!(matches!(
        status_file.read().unwrap().unwrap().reason_code,
        ReasonCode::Stopped
    ));
}

fn poll_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for server lifecycle state"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(unix)]
fn send_exit_signal(pid: u32) {
    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
}

#[cfg(windows)]
fn has_console() -> bool {
    let mut process = [0];
    // 缓冲区用于探测当前进程是否已附着到控制台。
    unsafe {
        windows_sys::Win32::System::Console::GetConsoleProcessList(process.as_mut_ptr(), 1) != 0
    }
}

#[cfg(windows)]
fn send_exit_signal(pid: u32) {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    // 子进程 PID 是新建组标识。显式组标识避免向测试运行器及其他进程广播。
    assert_ne!(pid, 0);
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
    assert_ne!(sent, 0, "{}", std::io::Error::last_os_error());
}
