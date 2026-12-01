//! `portui`: the full-screen dashboard. Same commands as `port`; bare `portui` opens the dashboard.
fn main() -> std::process::ExitCode {
    port_cli::entry::run(port_cli::entry::Frontend::Tui)
}
