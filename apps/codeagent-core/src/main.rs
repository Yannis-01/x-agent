//! Core process entry; startup and assembly live in core-bootstrap.
fn main() -> std::process::ExitCode {
    core_bootstrap::cli::main()
}
