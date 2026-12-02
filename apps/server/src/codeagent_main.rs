//! User-facing product CLI entry point.
fn main() -> std::process::ExitCode {
    core_bootstrap::cli::main_with_commands(env!("CARGO_PKG_VERSION"))
}
