//! Development launcher for the Windows PowerShell entry.
use std::{
    io,
    process::{ExitCode, ExitStatus},
};

fn main() -> ExitCode {
    match run(std::env::args_os().skip(1)) {
        Ok(status) => ExitCode::from(
            status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .unwrap_or(2),
        ),
        Err(error) => {
            eprintln!("Could not launch CodeAgent: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(windows)]
fn run(args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<ExitStatus> {
    use std::{
        path::Path,
        process::{Command, Stdio},
    };

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev.ps1");
    let build = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .arg("cli-build")
        .stderr(Stdio::inherit())
        .output()?;
    if !build.status.success() {
        return Ok(build.status);
    }
    let path = std::str::from_utf8(&build.stdout).map_err(io::Error::other)?;
    let executable = Path::new(path.trim_end_matches(['\r', '\n']));
    if !executable.is_absolute() {
        return Err(io::Error::other(
            "development script did not report an absolute executable path",
        ));
    }
    Command::new(executable).args(args).status()
}

#[cfg(not(windows))]
fn run(_: impl Iterator<Item = std::ffi::OsString>) -> io::Result<ExitStatus> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the development script requires Windows PowerShell",
    ))
}
