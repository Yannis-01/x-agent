//! Local lifecycle commands run before any Agent or command-plugin assembly.
use codeagent_plugin_updates_and_operations::shared_host;
use std::{ffi::OsString, io, path::PathBuf};

const USAGE: &str = "codeagent [host] <status|start|restart|stop> [--data-dir <absolute-path>] [--expected-revision <number>]";

pub(super) fn arguments(args: &[OsString]) -> Option<&[OsString]> {
    match args.first()?.to_str()? {
        "host" => Some(&args[1..]),
        "status" | "start" | "restart" | "stop" => Some(args),
        _ => None,
    }
}

pub(super) fn run(args: &[OsString]) -> io::Result<u8> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(0);
    }
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let command = args
        .first()
        .and_then(|arg| arg.to_str())
        .ok_or_else(invalid)?;
    if !matches!(command, "status" | "start" | "restart" | "stop") {
        return Err(invalid());
    }
    let mut directory = None;
    let mut expected = None;
    let mut rest = args[1..].iter();
    while let Some(flag) = rest.next() {
        match flag.to_str() {
            Some("--data-dir") if directory.is_none() => {
                directory = Some(PathBuf::from(rest.next().ok_or_else(invalid)?))
            }
            Some("--expected-revision") if expected.is_none() && command != "status" => {
                expected = Some(
                    rest.next()
                        .and_then(|value| value.to_str()?.parse::<u64>().ok())
                        .ok_or_else(invalid)?,
                );
            }
            _ => return Err(invalid()),
        }
    }
    let directory = directory
        .map(Ok)
        .unwrap_or_else(super::resident_data_dir::default_data_dir)?;
    if !directory.is_absolute() {
        return Err(invalid());
    }
    if command != "status" {
        crate::service::create_data_dir(&directory)?;
        if command == "restart" {
            super::service_manager::resident::restart(&directory, expected)?;
        } else {
            super::service_manager::resident::manage(&directory, command == "start", expected)?;
        }
    }
    let status = shared_host::status(&directory)?;
    let mut view = serde_json::to_value(&status)?;
    view["installed_version"] = env!("CARGO_PKG_VERSION").into();
    view["running_version"] = if status.running {
        serde_json::json!(super::resident::running_version(&directory, false))
    } else {
        serde_json::Value::Null
    };
    serde_json::to_writer(io::stdout().lock(), &view)?;
    println!();
    Ok(0)
}
