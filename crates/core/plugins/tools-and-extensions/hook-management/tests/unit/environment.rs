use super::*;
#[test]
fn fifo_is_rejected_without_waiting_for_a_writer() {
    use std::{
        os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fifo");
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let writer_path = path.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let _ = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(writer_path);
    });
    let started = Instant::now();
    assert!(read(&path).is_err());
    assert!(started.elapsed() < Duration::from_millis(200));
    writer.join().unwrap();
}
