use super::*;
use std::path::Path;

#[test]
fn ut_node_version_must_meet_runtime_minimum() {
    for (output, supported) in [
        ("v22.17.1", false),
        ("v22.18.0\n", true),
        ("v24.1.0", true),
        ("invalid output", false),
    ] {
        assert_eq!(
            parse_node_version(output).is_some_and(|version| version >= MIN_NODE_VERSION),
            supported,
            "{output:?}"
        );
    }
}

fn node() -> String {
    std::env::var("CODEAGENT_SIDECAR_NODE").unwrap_or_else(|_| "node".to_owned())
}

async fn read_line(reader: &mut dyn SidecarReader) -> Vec<u8> {
    let Some(ReadFrame::Line(bytes)) = reader.recv().await.unwrap() else {
        panic!("缺少通道数据帧");
    };
    bytes
}

#[tokio::test]
async fn ut_process_transport_does_not_cache_node_version_launch_failure() {
    let directory = tempfile::tempdir().unwrap();
    let missing_node = directory.path().join("node");
    let transport = UnitProcessTransport::new(missing_node.to_str().unwrap(), "missing-entry.mjs");
    for _ in 0..2 {
        let error = transport.connect().await.err().unwrap();
        assert_eq!(error.kind, SidecarErrorKind::NodeUnavailable);
        assert!(transport.node_version_check.get().is_none());
    }
}

#[tokio::test]
async fn ut_unit_channel_discards_oversized_frame_and_filters_environment() {
    let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transport-framing.mjs");
    // SAFETY: 测试进程内只在这里设置该变量，用来确认它不会进入单元。
    unsafe { std::env::set_var("CODEAGENT_TRANSPORT_TEST_SECRET", "1") };
    let transport = UnitProcessTransport::new(&node(), &entry.to_string_lossy())
        .with_env("CODEAGENT_TRANSPORT_TEST_EXTRA", "1")
        .with_env("CODEAGENT_SESSION_PROFILE_TEST", "fixture")
        .with_env("CodeAgent_Session_Profile_Test_Mixed", "fixture");
    let (mut reader, _writer) = transport.connect().await.unwrap();
    assert!(matches!(
        reader.recv().await.unwrap(),
        Some(ReadFrame::Oversized { .. })
    ));
    let frame = String::from_utf8(read_line(&mut *reader).await).unwrap();
    assert!(frame.contains("\"ready\":true"), "{frame}");
    let report = String::from_utf8(read_line(&mut *reader).await).unwrap();
    assert!(
        report.contains("CODEAGENT_TRANSPORT_TEST_EXTRA"),
        "{report}"
    );
    assert!(
        !report.contains("CODEAGENT_TRANSPORT_TEST_SECRET"),
        "{report}"
    );
    assert!(
        !report
            .to_ascii_uppercase()
            .contains("CODEAGENT_SESSION_PROFILE_"),
        "{report}"
    );
    transport.shutdown().await.unwrap();
    assert!(reader.recv().await.unwrap().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn ut_shutdown_kills_long_lived_child_and_joins_stderr_reader() {
    check_child_shutdown(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn ut_shutdown_joins_stderr_reader_without_eof() {
    check_child_shutdown(true).await;
}

#[cfg(unix)]
async fn check_child_shutdown(detached: bool) {
    let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/long-lived-child.mjs");
    let temporary = tempfile::tempdir().unwrap();
    let term_marker = temporary.path().join("received-term");
    let transport = UnitProcessTransport::new(&node(), &entry.to_string_lossy())
        .with_env(
            "CODEAGENT_TEST_DETACH_CHILD",
            if detached { "1" } else { "0" },
        )
        .with_env("CODEAGENT_TEST_TERM_MARKER", term_marker.to_str().unwrap());
    let (mut reader, _writer) = transport.connect().await.unwrap();
    let frame = timeout(Duration::from_secs(5), read_line(&mut *reader))
        .await
        .unwrap();
    #[derive(serde::Deserialize)]
    struct Pids {
        unit: libc::pid_t,
        child: libc::pid_t,
    }
    let pids: Pids = serde_json::from_slice(&frame).unwrap();
    struct ChildCleanup(libc::pid_t);
    impl Drop for ChildCleanup {
        fn drop(&mut self) {
            let _ = signal_group(self.0, libc::SIGKILL);
        }
    }
    assert!(pids.unit > 0 && pids.child > 0);
    let _detached_cleanup = detached.then(|| ChildCleanup(pids.child));
    // SAFETY: 两个 PID 均由已启动的测试夹具报告。
    assert_eq!(unsafe { libc::getpgid(pids.unit) }, pids.unit);
    assert_eq!(
        unsafe { libc::getpgid(pids.child) },
        if detached { pids.child } else { pids.unit }
    );
    let stderr_abort = transport
        .process
        .lock()
        .await
        .as_ref()
        .unwrap()
        .stderr_task
        .as_ref()
        .unwrap()
        .abort_handle();
    assert!(!stderr_abort.is_finished());
    timeout(Duration::from_secs(5), transport.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(stderr_abort.is_finished());
    if detached {
        assert!(signal_group(pids.child, 0).unwrap());
    } else {
        timeout(Duration::from_secs(5), async {
            while child_is_running(pids.child) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("关停后长驻子进程仍在运行");
        assert_eq!(std::fs::read_to_string(term_marker).unwrap(), "SIGTERM");
    }
}

#[cfg(unix)]
fn child_is_running(pid: libc::pid_t) -> bool {
    // SAFETY: pid 是测试夹具报告的正整数。信号 0 只检查进程是否存在。
    if unsafe { libc::kill(pid, 0) } == -1 {
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some((_, state)) = stat.rsplit_once(") ")
        && state.starts_with("Z ")
    {
        return false;
    }
    true
}
