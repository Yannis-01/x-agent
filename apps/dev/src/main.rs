//! Development launcher for the Windows PowerShell entry.
use std::{ffi::OsStr, io, process::ExitCode};

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new("dev")) {
        eprintln!("Usage: cargo run dev <codeagent arguments>");
        return ExitCode::from(1);
    }
    match run(args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("Could not run the CodeAgent development script: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(windows)]
fn run(args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<u8> {
    use std::{fmt::Write as _, os::windows::ffi::OsStrExt, path::Path, process::Command};

    let mut payload = String::new();
    let mut count = 0usize;
    for arg in args {
        if count != 0 {
            payload.push(',');
        }
        for unit in arg.encode_wide() {
            write!(payload, "{unit:04x}").map_err(io::Error::other)?;
        }
        count = count.saturating_add(1);
    }
    let packet = format!("{count}:{payload}");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev.ps1");
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(script)
        .args(["cli", "-CliArgumentPacket", &packet])
        .status()?;
    Ok(status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(2))
}

#[cfg(not(windows))]
fn run(_: impl Iterator<Item = std::ffi::OsString>) -> io::Result<u8> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the development script requires Windows PowerShell",
    ))
}
