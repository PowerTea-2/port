//! Terminal helpers for the plain CLI (no TUI library): raw mode for the PTY relay and the window
//! size, with plain termios/ioctl calls on stdin/stdout.
use std::io;

/// Raw mode on stdin while alive; the previous settings are restored on drop. Does nothing (and
/// restores nothing) when stdin is not a terminal.
pub struct RawGuard(Option<libc::termios>);

impl RawGuard {
    pub fn new() -> Self {
        // SAFETY: tcgetattr/tcsetattr on fd 0 with a zero-initialised termios they fill in.
        unsafe {
            let mut orig: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut orig) != 0 {
                return RawGuard(None);
            }
            let mut raw = orig;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(0, libc::TCSANOW, &raw) != 0 {
                return RawGuard(None);
            }
            RawGuard(Some(orig))
        }
    }
}

impl Default for RawGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        if let Some(orig) = self.0 {
            // SAFETY: restoring settings read from the same fd.
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &orig);
            }
        }
    }
}

/// Terminal size as (columns, rows) from stdout, then stdin.
pub fn size() -> io::Result<(u16, u16)> {
    for fd in [1, 0] {
        // SAFETY: TIOCGWINSZ fills a winsize struct we own.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            return Ok((ws.ws_col, ws.ws_row));
        }
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, "not a terminal"))
}
