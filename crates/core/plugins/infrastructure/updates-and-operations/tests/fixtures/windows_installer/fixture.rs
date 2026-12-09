//! The Windows-only test cert signs this fixture. It only writes to a marked temporary root.

use std::{env, fs, path::PathBuf, process, thread, time::Duration};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCommandLineW() -> *const u16;
}

fn main() {
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--health-check")) {
        let installed = env::current_exe().unwrap();
        process::exit(if installed.with_extension("failure").exists() {
            9
        } else {
            0
        });
    }
    let command = unsafe {
        let raw = GetCommandLineW();
        let len = (0..).position(|index| *raw.add(index) == 0).unwrap();
        String::from_utf16(std::slice::from_raw_parts(raw, len)).unwrap()
    };
    let (_, destination) = command.split_once(" /S /D=").unwrap();
    let root = PathBuf::from(destination);
    assert!(root.is_absolute());
    let mode = fs::read_to_string(root.join("codeagent-windows-installer-fixture")).unwrap();
    let version = "4.0.0";
    let commit = "ccccccc";
    let candidate = root.join("versions").join(version).join(commit);
    // The managed launcher only starts the native layout. The old installer layout is kept
    // for the rollback scenario.
    let executable = if mode == "legacy-layout" {
        "codeagent-core.exe"
    } else {
        "codeagent-server.exe"
    };
    let program = candidate.join("bin").join(executable);
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    let health_program = root.join("fixture-health.exe");
    let fixture = if health_program.is_file() {
        health_program
    } else {
        env::current_exe().unwrap()
    };
    fs::copy(fixture, &program).unwrap();
    if mode == "unhealthy" {
        fs::write(program.with_extension("failure"), b"").unwrap();
    }
    fs::write(candidate.join("install.complete"), b"ok").unwrap();
    fs::remove_file(root.join("previous.json")).unwrap();
    fs::write(
        root.join("current.json"),
        format!(r#"{{"version":"{version}","commitId":"{commit}"}}"#),
    )
    .unwrap();
    fs::write(root.join("installer-started"), process::id().to_string()).unwrap();
    if mode == "pause" {
        thread::sleep(Duration::from_secs(90));
    }
}
