//! Native process adapter for the default product command host.

use std::{env, ffi::OsString, io, process::ExitCode};

use super::{
    BuildMetadata, CommandOptions, FeatureFlagStartup, FeatureFlagStartupFactory, command_host,
    command_version, extract_inspector, host_command, inspector_addr, prepare_update_task, run,
};

/// Start Core, with top-level commands supplied by the configured CLI plugins.
pub fn main_with_commands(version: &str) -> ExitCode {
    run_main(
        env::args_os().skip(1),
        Some(version),
        None,
        CommandOptions::default(),
    )
}

/// Dispatch product commands and pass interactive invocations to the bundled terminal.
pub fn main_with_tui(version: &str) -> ExitCode {
    main_with_tui_build(version, BuildMetadata::default())
}

/// Dispatch the desktop product with its compile-time release identity.
pub fn main_with_tui_build(version: &str, build: BuildMetadata) -> ExitCode {
    let options = CommandOptions {
        with_tui: true,
        build,
        ..Default::default()
    };
    product_main(version, options)
}

/// Dispatch the desktop product with an SDK binding for ACP service invocations.
#[cfg(feature = "acp")]
pub fn main_with_tui_acp(
    version: &str,
    build: BuildMetadata,
    connect: super::AcpConnect,
) -> ExitCode {
    product_main(
        version,
        CommandOptions {
            with_tui: true,
            build,
            acp_connect: Some(connect),
            ..Default::default()
        },
    )
}

fn product_main(version: &str, options: CommandOptions) -> ExitCode {
    let mut args = env::args_os().skip(1).peekable();
    if args.peek().is_none() && codeagent_plugin_cli_tui_commands::implicit_tui_is_missing() {
        return run_main(
            std::iter::once("--help".into()),
            Some(version),
            None,
            options,
        );
    }
    run_main(args, Some(version), None, options)
}

/// Start a product with a trusted feature-flag provider.
/// The factory runs only when mounting the normal service. A version enables the top-level CLI commands.
pub fn main_with_feature_flag_provider(
    version: Option<&str>,
    make_provider: impl FnOnce() -> FeatureFlagStartup + Send + 'static,
) -> ExitCode {
    run_main(
        env::args_os().skip(1),
        version,
        Some(Box::new(make_provider)),
        CommandOptions::default(),
    )
}

pub(super) fn run_main(
    args: impl Iterator<Item = OsString>,
    version: Option<&str>,
    feature_flags: Option<FeatureFlagStartupFactory>,
    options: CommandOptions,
) -> ExitCode {
    let args = match extract_inspector(args.collect()) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("CodeAgent service error: {error}");
            return ExitCode::FAILURE;
        }
    };
    if options.with_tui && args.is_empty() && inspector_addr().is_some() {
        eprintln!(
            "--inspector 在 TUI 共享模式下不会启动；请使用 codeagent --standalone --inspector <port> 或 codeagent serve --inspector <port>"
        );
    }
    if let Some(args) = host_command::arguments(&args) {
        return command_exit_code(host_command::run(args));
    }
    if let Some(code) = prepare_update_task(&args) {
        return ExitCode::from(code);
    }
    if let Some(version) = command_version(&args, version, options.with_tui) {
        let result = command_host::run_from_process(args, version, options);
        return command_exit_code(result);
    }
    let result = core_bootstrap_runtime::host::run(run(args.into_iter(), feature_flags, options));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("CodeAgent service error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn command_exit_code(result: io::Result<u8>) -> ExitCode {
    match result {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("CodeAgent command error: {error}");
            ExitCode::from(2)
        }
    }
}
