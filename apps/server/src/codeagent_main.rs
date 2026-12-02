//! User-facing product CLI entry point.
fn main() -> std::process::ExitCode {
    core_bootstrap::cli::main_with_commands(
        option_env!("CODEAGENT3_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    )
}
