//! Product entry with the default interactive command.
fn main() -> std::process::ExitCode {
    let version = option_env!("CODEAGENT3_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    core_bootstrap::cli::main_with_tui(version)
}
