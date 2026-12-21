use std::{
    fs,
    time::{Duration, SystemTime},
};

use codeagent_plugin_memory_management::memory_dream::{
    ProcessProbe, default_process_probe, read_last_consolidated_at, rollback_consolidation_lock,
    try_acquire_consolidation_lock_as,
};

struct FakeProbe(bool);

impl ProcessProbe for FakeProbe {
    fn is_alive(&self, _: u32) -> bool {
        self.0
    }
}

fn set_mtime(path: &std::path::Path, age: Duration) {
    let modified = SystemTime::now() - age;
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

fn current_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn acquire_writes_pid_and_blocks_while_alive() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    assert_eq!(read_last_consolidated_at(&dir), 0_i64);
    let now = current_ms();
    let prior =
        try_acquire_consolidation_lock_as(&dir, 1001_u32, now, 3_600_000_i64, &FakeProbe(true))
            .expect("fresh lock acquired");
    assert_eq!(prior, 0_i64);
    assert_eq!(
        fs::read_to_string(temp.path().join(".consolidate-lock"))
            .unwrap()
            .trim(),
        "1001"
    );
    assert!(
        try_acquire_consolidation_lock_as(
            &dir,
            1002_u32,
            now + 1_i64,
            3_600_000_i64,
            &FakeProbe(true)
        )
        .is_none()
    );
    assert!(read_last_consolidated_at(&dir) > 0_i64);
}

#[test]
fn stale_lock_reclaimed_even_if_pid_alive_and_dead_pid_reclaimed() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let lock = temp.path().join(".consolidate-lock");
    let now = current_ms();
    fs::write(&lock, "2001").unwrap();
    set_mtime(&lock, Duration::from_secs(3_700));
    let prior =
        try_acquire_consolidation_lock_as(&dir, 2002_u32, now, 3_600_000_i64, &FakeProbe(true))
            .expect("stale lock reclaimed");
    assert!(prior > 0_i64);
    assert_eq!(fs::read_to_string(&lock).unwrap().trim(), "2002");

    fs::write(&lock, "3001").unwrap();
    let current_age = Duration::from_secs(10);
    set_mtime(&lock, current_age);
    let prior =
        try_acquire_consolidation_lock_as(&dir, 3002_u32, now, 3_600_000_i64, &FakeProbe(false))
            .expect("dead holder reclaimed");
    assert!(prior > 0_i64);
    assert_eq!(fs::read_to_string(&lock).unwrap().trim(), "3002");
}

#[test]
fn rollback_clears_body_restores_mtime_or_removes_lock() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let lock = temp.path().join(".consolidate-lock");
    fs::write(&lock, "123").unwrap();
    let prior_time = SystemTime::UNIX_EPOCH + Duration::from_millis(1_000_000);
    fs::File::options()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_modified(prior_time)
        .unwrap();
    let prior_ms = codeagent_plugin_memory_management::memory_dream::file_mtime_ms(&lock).unwrap();
    rollback_consolidation_lock(&dir, prior_ms);
    assert_eq!(fs::read_to_string(&lock).unwrap(), "");
    let restored = codeagent_plugin_memory_management::memory_dream::file_mtime_ms(&lock).unwrap();
    assert_eq!(restored, prior_ms);

    rollback_consolidation_lock(&dir, 0_i64);
    assert!(!lock.exists());
}

#[test]
fn concurrent_reclaim_last_writer_wins() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_string_lossy().into_owned();
    let lock = temp.path().join(".consolidate-lock");
    let now = current_ms();
    fs::write(&lock, "4001").unwrap();
    set_mtime(&lock, Duration::from_secs(4_000));
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let probe = std::sync::Arc::new(FakeProbe(false));
    let handles: Vec<_> = [5001_u32, 5002_u32]
        .into_iter()
        .map(|pid| {
            let dir = dir.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            let probe = std::sync::Arc::clone(&probe);
            std::thread::spawn(move || {
                barrier.wait();
                try_acquire_consolidation_lock_as(&dir, pid, now, 3_600_000_i64, probe.as_ref())
            })
        })
        .collect();
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(
        results.iter().filter(|value| value.is_some()).count(),
        1_usize
    );
    let body = fs::read_to_string(&lock).unwrap();
    assert!(body.trim() == "5001" || body.trim() == "5002");
    assert!(!default_process_probe().is_alive(0_u32));
}
