use super::{ExitRegistration, REGISTRY};

#[tokio::test]
async fn reaping_unregisters_the_pid_and_a_stale_guard_cannot_remove_its_replacement() {
    let mut command = tokio::process::Command::new("/bin/sh");
    command.args(["-c", "exit 0"]);
    let (mut child, mut registration) = ExitRegistration::spawn(&mut command).unwrap();
    let pid = child.id().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while registration.try_wait(&mut child).unwrap().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let native_pid = libc::pid_t::try_from(pid).unwrap();
    assert!(!REGISTRY.lock().unwrap().children.contains(&native_pid));

    // Model reassignment of the numeric PID without depending on OS wraparound.
    REGISTRY.lock().unwrap().children.insert(native_pid);
    let replacement = ExitRegistration {
        pid: native_pid,
        active: true,
    };
    drop(registration);
    assert!(REGISTRY.lock().unwrap().children.contains(&native_pid));
    drop(replacement);
}
