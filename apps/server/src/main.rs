//! Native product entry. The Core CLI selects interactive, service, or headless mode.
use core_bootstrap::cli::{BuildMetadata, main_with_tui_build};

fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "generate") {
        return match generate(args) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("generate: {error}");
                std::process::ExitCode::from(2)
            }
        };
    }
    let version = option_env!("CODEAGENT3_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    // Packagers supply the pair together. Never mix a host revision with a PR timestamp.
    let host = BuildMetadata::default();
    let build = match (
        option_env!("CODEAGENT_PR_BUILD_COMMIT"),
        option_env!("CODEAGENT_PR_BUILD_TIME"),
    ) {
        (Some(commit_id), Some(build_time))
            if host.commit_id.is_none() && host.build_time.is_none() =>
        {
            BuildMetadata {
                commit_id: Some(commit_id),
                build_time: Some(build_time),
            }
        }
        _ => host,
    };
    main_with_tui_build(version, build)
}

// Offline export never enters the terminal or constructs the service runtime.
fn generate(mut args: impl Iterator<Item = std::ffi::OsString>) -> std::io::Result<()> {
    use std::io::Write;
    let usage = "codeagent generate [v1|v2]";
    let version = match (args.next(), args.next()) {
        (None, None) => core_openapi::Version::V2,
        (Some(arg), None) if arg == "v1" => core_openapi::Version::V1,
        (Some(arg), None) if arg == "v2" => core_openapi::Version::V2,
        (Some(arg), None) if arg == "--help" => return writeln!(std::io::stdout(), "{usage}"),
        _ => return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, usage)),
    };
    let document = core_openapi::export_openapi(version)?;
    let mut target = tempfile::NamedTempFile::new_in(".")?;
    writeln!(target, "{document:#}")?;
    target.as_file().sync_all()?;
    target.persist_noclobber("openapi.json")?;
    Ok(())
}
