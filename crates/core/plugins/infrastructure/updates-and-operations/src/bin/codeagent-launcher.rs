use codeagent_plugin_updates_and_operations::release_install::{
    ReleaseInstall, TOOL_VERSION_CHECK, resolve_tool_root, validate_tool_versions,
};
use std::{env, ffi::OsString, io, path::PathBuf};

const USAGE: &str =
    "codeagent-launcher [--root <install-root>] [--registered-service] [-- <codeagent arguments>]";

fn main() {
    match codeagent_environment_host::run(run) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("codeagent-launcher: {error}");
            if error.kind() == io::ErrorKind::InvalidInput {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
            std::process::exit(1);
        }
    }
}

fn run() -> io::Result<i32> {
    let mut args = env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|arg| arg == TOOL_VERSION_CHECK) {
        return validate_tool_versions(args.skip(1)).map(|()| 0);
    }
    if args
        .peek()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("{USAGE}");
        return Ok(0);
    }
    let explicit =
        if args.peek().is_some_and(|arg| arg == "--root") {
            args.next();
            Some(args.next().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "missing launch root")
            })?)
        } else {
            None
        };
    let root = resolve_tool_root(explicit, false)?;
    let registered = args.peek().is_some_and(|arg| arg == "--registered-service");
    if registered {
        args.next();
    }
    if args.peek().is_some_and(|arg| arg == "--") {
        args.next();
    }
    let child_args = args.collect::<Vec<_>>();
    launch(root, child_args, registered)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn launch(root: PathBuf, args: Vec<OsString>, registered: bool) -> io::Result<i32> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::signal::unix::{SignalKind, signal};

    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?
        .block_on(async {
            let mut interrupt = signal(SignalKind::interrupt())?;
            let mut terminate = signal(SignalKind::terminate())?;
            let stopping = Arc::new(AtomicBool::new(false));
            let requested = Arc::clone(&stopping);
            let mut child = tokio::task::spawn_blocking(move || {
                run_service(&root, &args, registered, || {
                    requested.load(Ordering::Acquire)
                })
            });
            let signal = async {
                tokio::select! {
                    _ = interrupt.recv() => {}
                    _ = terminate.recv() => {}
                }
            };
            tokio::select! {
                result = &mut child => result.map_err(io::Error::other)?,
                () = signal => {
                    stopping.store(true, Ordering::Release);
                    child.await.map_err(io::Error::other)?
                }
            }
        })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn launch(root: PathBuf, args: Vec<OsString>, registered: bool) -> io::Result<i32> {
    run_service(&root, &args, registered, || false)
}

fn run_service(
    root: &std::path::Path,
    args: &[OsString],
    registered: bool,
    interrupted: impl Fn() -> bool,
) -> io::Result<i32> {
    if registered {
        return ReleaseInstall::open_managed(root)?.launch_registered_service(args, interrupted);
    }
    ReleaseInstall::open(root)?.launch(args, interrupted)
}
