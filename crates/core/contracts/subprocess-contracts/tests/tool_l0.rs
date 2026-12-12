//! Existing Subprocess contract cases extracted from frozen a4.
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, time::Duration};
use subprocess_contracts::*;

#[test]
fn subprocess_and_shell_specs_require_explicit_safe_limits() {
    let absolute = if cfg!(windows) {
        PathBuf::from(r"C:\Windows\System32\cmd.exe")
    } else {
        PathBuf::from("/bin/sh")
    };
    let cwd = if cfg!(windows) {
        PathBuf::from(r"C:\workspace")
    } else {
        PathBuf::from("/workspace")
    };
    let spec = SubprocessSpec {
        program: absolute,
        args: Vec::new(),
        cwd: cwd.clone(),
        env: BTreeMap::<OsString, Option<OsString>>::new(),
        stdin: SubprocessStdin::Ignore,
        stdout: SubprocessOutputMode::Capture { max_bytes: 1024 },
        stderr: SubprocessOutputMode::Capture { max_bytes: 1024 },
        merge_output: false,
        termination_grace: Duration::from_secs(1),
        cancellation: CancellationToken::new(),
        on_output: None,
    };
    assert!(spec.validate().is_ok());

    let mut invalid = spec;
    invalid.program = PathBuf::from("relative-program");
    assert!(invalid.validate().is_err());
}

#[test]
fn l0_provider_traits_are_object_safe_send_and_sync() {
    fn assert_port<T: ?Sized + Send + Sync + 'static>() {}
    assert_port::<dyn SubprocessExecutor>();
    assert_port::<dyn SubprocessHandle>();
}
