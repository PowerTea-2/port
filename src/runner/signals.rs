//! Process signals, one documented policy:
//! - SIGTERM / SIGHUP to `port`: set a flag; the running loop forwards SIGTERM to the child's
//!   process group, keeps waiting for it (a running emerge is never abandoned or SIGKILLed by
//!   port), then returns normally so terminal guards restore the screen.
//! - SIGWINCH: set a flag; the loop resizes the PTY, which makes the kernel deliver SIGWINCH to
//!   the child so Portage's progress output reflows.
//! - SIGTSTP (Ctrl-Z): ignored by `port`, and the Ctrl-Z byte is not forwarded to the child. The
//!   child lives in its own session with no shell to resume it, so stopping it would hang the
//!   transaction. A one-line notice is shown instead.
//! - SIGINT: Ctrl-C reaches the child as a byte through the PTY (raw mode); while a plain
//!   inherited child runs, `port` ignores it and lets the child handle it.
use std::sync::atomic::{AtomicBool, Ordering};

static TERM: AtomicBool = AtomicBool::new(false);
static WINCH: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::SeqCst);
}
extern "C" fn on_winch(_: libc::c_int) {
    WINCH.store(true, Ordering::SeqCst);
}

/// Installs the handlers. Safe to call more than once.
pub fn install() {
    // SAFETY: handlers only store to atomics (async-signal-safe); SIG_IGN is always valid.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGWINCH, on_winch as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTSTP, libc::SIG_IGN);
    }
}

/// True once per received SIGTERM/SIGHUP.
pub fn take_term() -> bool {
    TERM.swap(false, Ordering::SeqCst)
}

/// True once per received SIGWINCH.
pub fn take_winch() -> bool {
    WINCH.swap(false, Ordering::SeqCst)
}

pub const CTRL_Z: u8 = 0x1a;

/// Removes Ctrl-Z bytes from input headed to a child; the bool says whether any were dropped.
pub fn filter_input(input: &[u8]) -> (Vec<u8>, bool) {
    let out: Vec<u8> = input.iter().copied().filter(|b| *b != CTRL_Z).collect();
    let dropped = out.len() != input.len();
    (out, dropped)
}

pub const SUSPEND_NOTICE: &str = "port: Ctrl-Z is disabled while a Portage command runs (it would stop emerge with nothing to resume it). Ctrl-C asks emerge to stop.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_z_is_filtered_everything_else_passes() {
        assert_eq!(filter_input(b"y\n"), (b"y\n".to_vec(), false));
        assert_eq!(filter_input(&[b'a', 0x1a, b'b']), (b"ab".to_vec(), true));
        assert_eq!(filter_input(&[0x03]), (vec![0x03], false));
    }

    #[test]
    fn term_and_winch_flags_fire_once() {
        install();
        // SAFETY: raising signals to ourselves; handlers are installed above.
        unsafe {
            libc::raise(libc::SIGTERM);
            libc::raise(libc::SIGWINCH);
        }
        assert!(take_term());
        assert!(!take_term());
        assert!(take_winch());
        assert!(!take_winch());
    }
}
