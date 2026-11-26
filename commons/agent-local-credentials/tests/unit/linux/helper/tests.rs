use super::*;
use std::{
    io,
    process::{Command, Stdio},
    time::Duration,
};

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

#[test]
fn helper_deadline_kills_and_reaps_nonresponsive_child() {
    let mut child = shell("while :; do :; done")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let error = finish(&mut child, Duration::from_millis(30)).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn helper_retains_status_and_bounds_output() {
    let output = run(
        shell("read -r line; printf '%s' \"$line\"; printf '%s' detail >&2; exit 1"),
        Some(b"hello\n"),
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(&output.stdout[..], b"hello");
    assert!(output.stderr_present);

    for script in ["printf '%05000d' 0", "printf '%05000d' 0 >&2"] {
        let error = run(shell(script), None, Duration::from_secs(2))
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
