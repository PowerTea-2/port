//! Shared `main` for both binaries. `port` is the plain CLI: it never starts a full-screen
//! interface (bare `port` prints a numbered menu, or help when there is no terminal), so it is safe
//! in scripts and cron. `portui` (feature `tui`) is the dashboard; the actions it runs use the
//! compact install screen and the flag wizard.
use crate::cli::Cli;
use crate::commands::{dispatch, Ctx};
use crate::config::Config;
use crate::errors::PortError;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frontend {
    /// `port`: plain terminal output only.
    Cli,
    /// `portui`: full-screen interface where a terminal allows it.
    Tui,
}

static TUI: AtomicBool = AtomicBool::new(false);

pub fn frontend() -> Frontend {
    if TUI.load(Ordering::SeqCst) {
        Frontend::Tui
    } else {
        Frontend::Cli
    }
}

/// Set once by the binary before anything else runs (and by tests).
pub fn set_frontend(f: Frontend) {
    TUI.store(f == Frontend::Tui && cfg!(feature = "tui"), Ordering::SeqCst);
}

/// The binary's own name for help, completions and man pages.
pub fn bin_name() -> &'static str {
    match frontend() {
        Frontend::Cli => "port",
        Frontend::Tui => "portui",
    }
}

pub fn command() -> clap::Command {
    let c = <Cli as clap::CommandFactory>::command().name(bin_name()).bin_name(bin_name());
    match frontend() {
        Frontend::Cli => c.about("A friendly frontend for Gentoo's Portage (plain command line; the dashboard is `portui`)"),
        Frontend::Tui => c.about("A friendly frontend for Gentoo's Portage: full-screen dashboard (same commands as `port`)"),
    }
}

fn init_logging() {
    if let Some(level) = std::env::var("PORT_LOG").ok().and_then(|v| v.parse::<tracing::Level>().ok()) {
        let _ = tracing_subscriber::fmt().with_max_level(level).with_writer(std::io::stderr).try_init();
    }
}

pub fn run(f: Frontend) -> ExitCode {
    // Rust ignores SIGPIPE, which turns `port world | head` into a panic. Restore the default so a
    // closed pipe ends the process quietly, like any other command-line tool.
    // SAFETY: setting a signal disposition to its default has no preconditions.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    set_frontend(f);
    crate::timing::init();
    crate::timing::mark("process start");
    crate::ui::install_panic_hook();
    crate::runner::signals::install();
    init_logging();
    if f == Frontend::Tui && std::env::args().next().map_or(false, |a| a.ends_with("ptui")) {
        eprintln!("portui: `ptui` is deprecated and will be removed in the next release; run `portui`");
    }
    let cli = match <Cli as clap::FromArgMatches>::from_arg_matches(&command().get_matches()) {
        Ok(c) => c,
        Err(e) => e.exit(),
    };
    let cfg = match Config::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}: {e}", bin_name());
            return ExitCode::from(crate::exitcode::USAGE as u8);
        }
    };
    let mut ctx = Ctx::new(cfg, cli.no_tui);
    match dispatch(cli, &mut ctx) {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("{}: {e:#}", bin_name());
            let code = match e.downcast_ref::<PortError>() {
                Some(PortError::RootRequired { .. }) => crate::exitcode::PRECONDITION as u8,
                Some(PortError::Cancelled) => crate::exitcode::CANCELLED as u8,
                Some(PortError::NoMatch(_)) => crate::exitcode::PRECONDITION as u8,
                Some(PortError::Precondition(_)) | Some(PortError::ToolMissing { .. }) => crate::exitcode::PRECONDITION as u8,
                Some(PortError::Parse(_)) => crate::exitcode::PARSE as u8,
                Some(PortError::Config(_)) | Some(PortError::Selection(_)) => crate::exitcode::USAGE as u8,
                _ => 1,
            };
            ExitCode::from(code)
        }
    }
}
