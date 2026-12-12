//! Native product entry. The Core CLI selects interactive, service, or headless mode.
use core_bootstrap::cli::{BuildMetadata, main_with_tui_build};

fn main() -> std::process::ExitCode {
    let version = option_env!("CODEAGENT3_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    // A new timestamp or revision only needs to invalidate this executable.
    let build = BuildMetadata {
        commit_id: option_env!("CODEAGENT_BUILD_COMMIT"),
        build_time: option_env!("CODEAGENT_BUILD_TIME"),
    };
    main_with_tui_build(version, build)
}
