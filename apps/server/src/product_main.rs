//! Product entry with the default interactive command.
fn main() -> std::process::ExitCode {
    core_bootstrap::cli::main_with_tui(env!("CARGO_PKG_VERSION"))
}
