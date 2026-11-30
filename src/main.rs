use clap::Parser;
use port_cli::cli::Cli;
use port_cli::commands::{dispatch, Ctx};
use port_cli::config::Config;
use port_cli::errors::PortError;
use std::process::ExitCode;

fn init_logging() {
    if let Some(level) = std::env::var("PORT_LOG").ok().and_then(|v| v.parse::<tracing::Level>().ok()) {
        let _ = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_writer(std::io::stderr)
            .try_init();
    }
}

fn main() -> ExitCode {
    // Rust ignores SIGPIPE, which turns `port world | head` into a panic. Restore the default so a
    // closed pipe ends the process quietly, like any other command-line tool.
    // SAFETY: setting a signal disposition to its default has no preconditions.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    port_cli::timing::init();
    port_cli::timing::mark("process start");
    port_cli::ui::install_panic_hook();
    port_cli::runner::signals::install();
    init_logging();
    let cli = Cli::parse();
    let cfg = match Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("port: {e}");
            return ExitCode::from(port_cli::exitcode::USAGE as u8);
        }
    };
    let mut ctx = Ctx::new(cfg, cli.no_tui);
    match dispatch(cli, &mut ctx) {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("port: {e:#}");
            let code = match e.downcast_ref::<PortError>() {
                Some(PortError::RootRequired { .. }) => port_cli::exitcode::PRECONDITION as u8,
                Some(PortError::Cancelled) => port_cli::exitcode::CANCELLED as u8,
                Some(PortError::NoMatch(_)) => port_cli::exitcode::PRECONDITION as u8,
                Some(PortError::Precondition(_)) | Some(PortError::ToolMissing { .. }) => port_cli::exitcode::PRECONDITION as u8,
                Some(PortError::Parse(_)) => port_cli::exitcode::PARSE as u8,
                Some(PortError::Config(_)) | Some(PortError::Selection(_)) => port_cli::exitcode::USAGE as u8,
                _ => 1,
            };
            ExitCode::from(code)
        }
    }
}
