//! `port`: the plain command-line interface (no full-screen interface, safe in scripts and cron).
fn main() -> std::process::ExitCode {
    port_cli::entry::run(port_cli::entry::Frontend::Cli)
}
