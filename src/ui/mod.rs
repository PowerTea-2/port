pub mod app;
pub mod flags;
pub mod installation;
pub mod larry;
pub mod menu;
pub mod mouse;
pub mod queue;
pub mod theme;

use crossterm::{
    cursor::Show,
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::io::{self, IsTerminal, Stdout};

/// Terminal guard: alternate screen + raw mode, always restored on drop.
pub struct Tui {
    pub terminal: Terminal<CrosstermBackend<Stdout>>,
    /// Mouse capture is active (requested and the terminal accepted it).
    pub mouse: bool,
}

impl Tui {
    pub fn enter() -> io::Result<Self> {
        Self::enter_with(false)
    }

    /// `mouse`: ask for mouse capture; a refusal silently leaves keyboard-only mode.
    pub fn enter_with(mouse: bool) -> io::Result<Self> {
        enable_raw_mode()?;
        let mut out = io::stdout();
        if let Err(e) = execute!(out, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(e);
        }
        let mouse = mouse && mouse::try_enable();
        Ok(Self {
            terminal: Terminal::new(CrosstermBackend::new(out))?,
            mouse,
        })
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if self.mouse {
            mouse::disable();
        }
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
    }
}

pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        mouse::disable(); // harmless when capture was never enabled
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
        prev(info);
    }));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMode {
    Compact,
    Plain,
}

/// The compact UI needs a real terminal on both ends; otherwise use plain output.
pub fn choose_ui_mode(stdin_tty: bool, stdout_tty: bool, no_tui_flag: bool, compact_cfg: bool) -> UiMode {
    if no_tui_flag || !compact_cfg || !stdin_tty || !stdout_tty {
        UiMode::Plain
    } else {
        UiMode::Compact
    }
}

pub fn detect_ui_mode(no_tui_flag: bool, compact_cfg: bool) -> UiMode {
    choose_ui_mode(io::stdin().is_terminal(), io::stdout().is_terminal(), no_tui_flag, compact_cfg)
}
