use super::*;
use std::ffi::OsStr;

#[test]
fn mount_plan_keeps_host_directories_out_and_namespaces_mandatory() {
    let mut command = Command::new(BUBBLEWRAP);
    add_mounts(
        &mut command,
        Path::new("/private/worker"),
        Path::new("/private/host.sock"),
    );
    let args: Vec<_> = command.as_std().get_args().collect();
    for required in [
        "--unshare-all",
        "--disable-userns",
        "--die-with-parent",
        "--remount-ro",
    ] {
        assert!(args.contains(&OsStr::new(required)));
    }
    for forbidden in [
        "--share-net",
        "--bind",
        "--proc",
        "/private",
        "/home",
        "/tmp",
    ] {
        assert!(!args.contains(&OsStr::new(forbidden)));
    }
    assert!(args.windows(3).any(|args| args
        == [
            OsStr::new("--ro-bind"),
            OsStr::new("/private/host.sock"),
            OsStr::new(GUEST_SOCKET)
        ]));
}
