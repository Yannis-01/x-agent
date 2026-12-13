use codeagent_plugin_updates_and_operations::release_install::{
    PrepareOutcome, ReleaseInstall, TOOL_VERSION_CHECK, UninstallOutcome, native_target,
    prepare_task_exit_code, resolve_legacy_prepare_root, resolve_tool_root, validate_tool_versions,
};
use std::{env, ffi::OsString, fs::File, io, io::Read, path::PathBuf, process::ExitCode};

const USAGE: &str = "codeagent-updater check|status|diagnose|install|uninstall|prepare [--root <install-root>]\n    install and offline prepare accept --archive <release.zip> --signature <release.zip.sig> --public-key <hex> [--sha256 <hex>]\n    prepare --refresh-tools uses a signed bundle with both tools to upgrade a stopped installation in place\n    prepare accepts a one-time --task <file>, or reads updates/update-task.json without artifact arguments";

fn main() -> ExitCode {
    match codeagent_environment_host::run(|| run(env::args_os().skip(1))) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("codeagent-updater: {error}");
            if error.kind() == io::ErrorKind::InvalidInput {
                eprintln!("{USAGE}");
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<u8> {
    let command = args.next().unwrap_or_else(|| "--help".into());
    if command == TOOL_VERSION_CHECK {
        return validate_tool_versions(args).map(|()| 0);
    }
    if matches!(command.to_str(), Some("--help" | "-h")) {
        println!("{USAGE}");
        return Ok(0);
    }
    let command = command.to_str().ok_or_else(usage_error)?;
    if !matches!(
        command,
        "check" | "status" | "diagnose" | "install" | "uninstall" | "prepare"
    ) {
        return Err(usage_error());
    }
    let signed_archive = matches!(command, "install" | "prepare");
    let mut root = None;
    let mut archive = None;
    let mut signature = None;
    let mut key = None;
    let mut checksum = None;
    let mut task = None;
    let mut refresh_tools = false;
    while let Some(flag) = args.next() {
        let target = match flag.to_str() {
            Some("--refresh-tools") if command == "prepare" && !refresh_tools => {
                refresh_tools = true;
                continue;
            }
            Some("--root") => &mut root,
            Some("--archive") if signed_archive => &mut archive,
            Some("--task") if command == "prepare" => &mut task,
            Some("--signature") if signed_archive => &mut signature,
            Some("--public-key") if signed_archive => &mut key,
            Some("--sha256") if signed_archive => &mut checksum,
            _ => return Err(usage_error()),
        };
        if target.is_some() {
            return Err(usage_error());
        }
        *target = Some(args.next().ok_or_else(usage_error)?);
    }
    if command == "prepare"
        && !refresh_tools
        && archive.is_none()
        && signature.is_none()
        && key.is_none()
        && checksum.is_none()
        && task.is_none()
    {
        let result = resolve_legacy_prepare_root(root).and_then(|root| {
            let install = ReleaseInstall::open(&root)?;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(install.prepare_legacy_task())
        });
        return match result {
            Ok(outcome) => Ok(prepare_exit_code(outcome)),
            Err(error) => {
                eprintln!("codeagent-updater: {error}");
                Ok(1)
            }
        };
    }

    let root = resolve_tool_root(root, command == "uninstall")?;
    if signed_archive {
        if let Some(task) = task {
            if refresh_tools
                || archive.is_some()
                || signature.is_some()
                || key.is_some()
                || checksum.is_some()
            {
                return Err(usage_error());
            }
            let install = ReleaseInstall::open(&root)?;
            return Ok(prepare_task_exit_code(
                install.prepare_task(&PathBuf::from(task)),
            ));
        }
        let archive = File::open(archive.ok_or_else(usage_error)?)?;
        let mut file = File::open(signature.ok_or_else(usage_error)?)?;
        let mut signature = [0; 64];
        file.read_exact(&mut signature)?;
        if file.read(&mut [0; 1])? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid release signature size",
            ));
        }
        let key = key.ok_or_else(usage_error)?;
        let mut public_key = [0; 32];
        hex::decode_to_slice(key.to_str().ok_or_else(usage_error)?, &mut public_key)
            .map_err(|_| usage_error())?;
        let checksum = checksum
            .as_ref()
            .map(|value| value.to_str().ok_or_else(usage_error))
            .transpose()?;
        if command == "install" {
            let build = ReleaseInstall::install(&root, archive, &signature, &public_key, checksum)?;
            println!("{}", serde_json::json!({ "current": build }));
            return Ok(0);
        }
        if refresh_tools {
            return Ok(prepare_exit_code(ReleaseInstall::prepare_refreshing_tools(
                &root,
                archive,
                &signature,
                &public_key,
                checksum,
            )?));
        }
        return Ok(prepare_exit_code(ReleaseInstall::open(&root)?.prepare(
            archive,
            &signature,
            &public_key,
            checksum,
            None,
        )?));
    }
    if command == "uninstall" {
        let disposition = match ReleaseInstall::uninstall(&root)? {
            UninstallOutcome::Removed => "removed",
            UninstallOutcome::NotInstalled => "not_installed",
        };
        println!("{}", serde_json::json!({ "disposition": disposition }));
        return Ok(0);
    }
    let install = ReleaseInstall::open_existing(&root)?;
    match command {
        "check" => println!(
            "{}",
            serde_json::json!({
                "target": native_target(), "current": install.current()?, "phase": install.status()?.state
            })
        ),
        "status" => println!(
            "{}",
            serde_json::to_string_pretty(&install.status_report()?)?
        ),
        "diagnose" => println!("{}", serde_json::to_string_pretty(&install.diagnose()?)?),
        _ => unreachable!(),
    }
    Ok(0)
}

fn prepare_exit_code(outcome: PrepareOutcome) -> u8 {
    match outcome {
        PrepareOutcome::Staged => 0,
        PrepareOutcome::NoUpdateNeeded => 3,
    }
}

fn usage_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid updater arguments")
}
