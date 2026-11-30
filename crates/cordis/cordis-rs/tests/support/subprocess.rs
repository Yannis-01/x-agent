//! Isolate regressions that would otherwise deadlock a test executor.
use std::{
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
pub fn run(test: &str, marker: &str) -> Output {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(marker, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= limit {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("isolated test timed out: {test}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "isolated test failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("CORDIS_SUBPROCESS_EXECUTED"),
        "child test was not executed"
    );
    output
}
