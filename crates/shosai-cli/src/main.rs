//! CLI adapter layer for Shosai (`shosai`).

use std::process::ExitCode;

#[expect(
    clippy::print_stdout,
    reason = "CLI entrypoint is the designated boundary for terminal output."
)]
fn main() -> ExitCode {
    println!(
        "shosai {} (core {})",
        env!("CARGO_PKG_VERSION"),
        shosai_store::core_version()
    );
    ExitCode::SUCCESS
}
