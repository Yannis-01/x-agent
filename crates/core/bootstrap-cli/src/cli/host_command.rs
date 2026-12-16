//! Local lifecycle commands run before any Agent or command-plugin assembly.
use codeagent_plugin_updates_and_operations::shared_host;
use std::{ffi::OsString, io, path::PathBuf};

const USAGE: &str = "codeagent [host] <status|start|restart|stop|web-code> [--data-dir <absolute-path>] [--expected-revision <number>] [--expected-boot-id <id> (stop only, requires revision)]";

pub(super) fn arguments(args: &[OsString]) -> Option<&[OsString]> {
    match args.first()?.to_str()? {
        "workspace"
            if args
                .get(1)
                .is_some_and(|arg| arg == "quarantine" || arg == "recovery") =>
        {
            Some(args)
        }
        "host" => Some(&args[1..]),
        "status" | "start" | "restart" | "stop" => Some(args),
        _ => None,
    }
}

pub(super) fn run(args: &[OsString]) -> io::Result<u8> {
    if args.first().is_some_and(|v| v == "workspace")
        && args
            .get(1)
            .is_some_and(|v| v == "quarantine" || v == "recovery")
    {
        return quarantine(&args[2..], args[1] == "recovery");
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return Ok(0);
    }
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let command = args
        .first()
        .and_then(|arg| arg.to_str())
        .ok_or_else(invalid)?;
    if !matches!(
        command,
        "status" | "start" | "restart" | "stop" | "web-code"
    ) {
        return Err(invalid());
    }
    let mut directory = None;
    let mut expected = None;
    let mut expected_boot = None;
    let mut rest = args[1..].iter();
    while let Some(flag) = rest.next() {
        match flag.to_str() {
            Some("--data-dir") if directory.is_none() => {
                directory = Some(PathBuf::from(rest.next().ok_or_else(invalid)?))
            }
            Some("--expected-boot-id") if expected_boot.is_none() && command == "stop" => {
                expected_boot = Some(
                    rest.next()
                        .and_then(|arg| arg.to_str())
                        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                        .ok_or_else(invalid)?,
                );
            }
            Some("--expected-revision")
                if expected.is_none() && matches!(command, "start" | "restart" | "stop") =>
            {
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
    if !directory.is_absolute() || (expected_boot.is_some() && expected.is_none()) {
        return Err(invalid());
    }
    if command == "web-code" {
        super::resident::web_code(&directory)?;
        return Ok(0);
    }
    if command != "status" {
        core_bootstrap_runtime::host::create_data_dir(&directory)?;
        if command == "restart" {
            super::service_manager::resident::restart(&directory, expected)?;
        } else {
            super::service_manager::resident::manage(
                &directory,
                command == "start",
                expected,
                expected_boot,
            )?;
        }
    }
    let status = shared_host::status(&directory)?;
    let mut view = serde_json::to_value(&status)?;
    view["installed_version"] = core_bootstrap_runtime::host::installed_version().into();
    let (version, boot_id, maintenance) = if status.running {
        super::resident::running_identity(
            &directory,
            super::service_manager::resident::is_managed(&directory)?,
        )
    } else {
        (None, None, false)
    };
    if maintenance {
        view["phase"] = "Maintenance".into();
    }
    match core_bootstrap_runtime::host::migration_recovery_image(&directory) {
        Ok(Some(path)) => {
            view["migration"] = serde_json::json!({"phase":"startup_unconfirmed", "backup":path});
        }
        Err(_) => view["migration"] = serde_json::json!({"phase":"recovery_requires_attention"}),
        Ok(None) => {}
    }
    view["running_version"] = serde_json::json!(version);
    view["boot_id"] = serde_json::json!(boot_id);
    serde_json::to_writer(io::stdout().lock(), &view)?;
    println!();
    Ok(0)
}

fn quarantine(args: &[OsString], recovery: bool) -> io::Result<u8> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "codeagent workspace (quarantine <status|clear> | recovery <status|resume|dismiss>) --workspace <workspace> [--data-dir <absolute-path>] [--expected-revision <number>]",
        )
    };
    let clear = match args.first().and_then(|v| v.to_str()) {
        Some("status") => false,
        Some("clear") if !recovery => true,
        Some("resume" | "dismiss") if recovery => true,
        _ => return Err(invalid()),
    };
    let mut flags = args[1..].iter();
    let (mut dir, mut workspace, mut revision) = (None, None, None);
    while let Some(flag) = flags.next() {
        let value = flags.next().ok_or_else(invalid)?;
        match flag.to_str() {
            Some("--workspace") if workspace.is_none() => {
                workspace = Some(value.to_str().ok_or_else(invalid)?)
            }
            Some("--data-dir") if dir.is_none() => dir = Some(PathBuf::from(value)),
            Some("--expected-revision") if revision.is_none() && clear => {
                revision = Some(
                    value
                        .to_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or_else(invalid)?,
                )
            }
            _ => return Err(invalid()),
        }
    }
    let directory = dir
        .map(Ok)
        .unwrap_or_else(super::resident_data_dir::default_data_dir)?;
    if !directory.is_absolute() || clear != revision.is_some() {
        return Err(invalid());
    }
    let canonical =
        core_runtime_services::event_scopes::normalize_workspace(workspace.ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    let workspace = canonical.as_str();
    let view = match (recovery, revision) {
        (true, Some(rev)) if args[0] == "dismiss" => {
            core_bootstrap_runtime::host::dismiss(&directory, workspace, rev)?
        }
        (true, Some(rev)) => {
            core_bootstrap_runtime::host::manual_resume(&directory, workspace, rev)?
        }
        _ => core_bootstrap_runtime::host::quarantine(&directory, workspace, revision)?,
    };
    serde_json::to_writer(io::stdout().lock(), &view)?;
    println!();
    Ok(0)
}
