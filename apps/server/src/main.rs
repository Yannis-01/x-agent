//! Native product entry. The Core CLI selects interactive, service, or headless mode.
use core_bootstrap::cli::BuildMetadata;

fn main() -> std::process::ExitCode {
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
    #[cfg(feature = "acp")]
    {
        let mut args = std::env::args_os().skip(1);
        if args
            .next()
            .is_some_and(|arg| arg == "acp" || arg == "--acp")
        {
            let startup = core_bootstrap::cli::AcpStartup::parse(args);
            for (key, value) in startup.environment() {
                // SAFETY: the product entry has not started the runtime or spawned threads.
                unsafe { std::env::set_var(key, value) };
            }
            return startup.run(build, codeagent_acp_sdk::connect);
        }
        core_bootstrap::cli::main_with_tui_acp(version, build, codeagent_acp_sdk::connect)
    }
    #[cfg(not(feature = "acp"))]
    core_bootstrap::cli::main_with_tui_build(version, build)
}
