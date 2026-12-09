//! End-to-end: the real `portui` binary (the dashboard) in a pseudo-terminal. Verifies the terminal
//! is restored on normal exit, on panic and on SIGTERM, and that mouse capture is enabled and disabled.
#![cfg(feature = "tui")]
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::Read;
use std::time::{Duration, Instant};

struct Run {
    out: std::sync::mpsc::Receiver<Vec<u8>>,
    writer: Box<dyn std::io::Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    seen: Vec<u8>,
    _dir: tempfile::TempDir,
}

fn start_with_bin(bin: &std::path::Path) -> Run {
    let mut r = start_inner(&[], Some(bin));
    r.seen.clear();
    r
}

fn start(extra_env: &[(&str, &str)]) -> Run {
    start_inner(extra_env, None)
}

fn start_inner(extra_env: &[(&str, &str)], bin: Option<&std::path::Path>) -> Run {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("bin")).unwrap();
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 110, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_portui"));
    cmd.env("PORT_TEST_PATH", bin.map(|b| b.to_path_buf()).unwrap_or_else(|| dir.path().join("bin")));
    cmd.env("PORT_TEST_STATE_DIR", dir.path().join("state"));
    cmd.env("HOME", dir.path());
    cmd.env("TERM", "xterm-256color");
    cmd.env_remove("NO_COLOR");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let writer = pair.master.take_writer().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    Run { out: rx, writer, child, master: pair.master, seen: Vec::new(), _dir: dir }
}

impl Run {
    fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.out.recv_timeout(left) {
                Ok(b) => self.seen.extend(b),
                Err(_) => break,
            }
        }
    }
    fn wait_for(&mut self, needle: &str, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            self.pump(100);
            if String::from_utf8_lossy(&self.seen).contains(needle) {
                return true;
            }
        }
        false
    }
    fn wait_exit(&mut self, secs: u64) -> Option<u32> {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if let Ok(Some(st)) = self.child.try_wait() {
                self.pump(300);
                return Some(st.exit_code());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.seen).into_owned()
    }
    /// Cooked mode (ICANON and ECHO on) as seen from the master side of the pty.
    fn cooked(&self) -> bool {
        let Some(fd) = self.master.as_raw_fd() else { return true };
        // SAFETY: termios is a plain struct filled by tcgetattr on a valid fd.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut t) } != 0 {
            return true;
        }
        t.c_lflag & libc::ICANON != 0 && t.c_lflag & libc::ECHO != 0
    }
}

const LEAVE_ALT: &str = "\x1b[?1049l";
const MOUSE_ON: &str = "\x1b[?1000h";
const MOUSE_OFF: &str = "\x1b[?1000l";

#[test]
fn dashboard_starts_and_esc_restores_the_terminal() {
    let mut r = start(&[]);
    assert!(r.wait_for("Select:", 15), "dashboard never rendered:\n{}", r.text());
    assert!(r.text().contains(MOUSE_ON), "mouse capture requested");
    use std::io::Write;
    r.writer.write_all(b"\x1b").unwrap();
    assert_eq!(r.wait_exit(10), Some(0), "{}", r.text());
    let t = r.text();
    assert!(t.contains(LEAVE_ALT) && t.contains(MOUSE_OFF), "alt screen left and mouse capture released");
    assert!(r.cooked(), "terminal back in cooked mode");
}

#[test]
fn panic_inside_the_dashboard_restores_the_terminal() {
    let mut r = start(&[("PORT_TEST_PANIC", "1")]);
    let code = r.wait_exit(15).expect("process did not exit");
    assert_ne!(code, 0);
    let t = r.text();
    assert!(t.contains("test panic inside the dashboard"), "{t}");
    assert!(t.contains(LEAVE_ALT), "alt screen left on panic");
    assert!(t.contains(MOUSE_OFF), "mouse capture released on panic");
    assert!(r.cooked(), "raw mode disabled on panic");
}

#[test]
fn sigterm_while_idle_exits_cleanly_with_the_terminal_restored() {
    let mut r = start(&[]);
    assert!(r.wait_for("Select:", 15), "{}", r.text());
    let pid = r.child.process_id().unwrap() as i32;
    // SAFETY: signalling our own test child.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    assert_eq!(r.wait_exit(10), Some(0), "{}", r.text());
    assert!(r.text().contains(LEAVE_ALT));
    assert!(r.cooked());
}

#[test]
fn ctrl_z_does_not_stop_the_dashboard() {
    let mut r = start(&[]);
    assert!(r.wait_for("Select:", 15), "{}", r.text());
    use std::io::Write;
    r.writer.write_all(&[0x1a]).unwrap(); // raw mode: arrives as a byte, not SIGTSTP
    r.pump(400);
    assert!(r.child.try_wait().unwrap().is_none(), "still running");
    r.writer.write_all(b"\x1b").unwrap();
    assert_eq!(r.wait_exit(10), Some(0));
}

#[test]
fn running_a_queue_hands_the_terminal_to_emerge() {
    use std::io::Write;
    let mut r = start(&[]);
    let bin = r._dir.path().join("bin");
    for (name, body) in [("emerge", "echo FAKE-EMERGE-RAN \"$@\"; exit 0"), ("portageq", "exit 0")] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    assert!(r.wait_for("Select:", 15), "{}", r.text());
    // item 3 is the first system-changing action that goes straight to emerge; pick update (1)
    r.writer.write_all(b"1\r").unwrap();
    assert!(r.wait_for("Execution plan", 10), "{}", r.text());
    r.writer.write_all(b"\r").unwrap();
    if unsafe { libc::geteuid() } != 0 {
        // As a normal user the queue is re-run through sudo, and root is never asked to run a
        // user-writable binary such as target/debug/port: port must refuse before anything runs.
        // (Without sudo/doas installed the refusal names the missing tool instead.)
        assert!(r.wait_for("Press Enter to return", 20), "{}", r.text());
        let t = r.text();
        assert!(t.contains("refusing to run") || t.contains("was not found in the system directories"), "expected an elevation refusal:\n{t}");
        assert!(!t.contains("FAKE-EMERGE-RAN"), "emerge must not run unelevated");
        assert!(t.contains(LEAVE_ALT), "TUI released the terminal for the message");
        r.writer.write_all(b"q\r").unwrap();
        assert_eq!(r.wait_exit(10), Some(0));
        assert!(r.cooked(), "terminal usable afterwards");
        return;
    }
    // As root: the TUI is gone; the plain terminal asks about fast mode (Enter: no), then
    // emerge's output is on the real terminal
    assert!(r.wait_for("Use fast version", 20), "{}", r.text());
    r.writer.write_all(b"\r").unwrap();
    let ok = r.wait_for("FAKE-EMERGE-RAN", 20);
    // answer any confirmation the workflow asks for, then quit whatever is on screen
    r.writer.write_all(b"n\r").ok();
    r.pump(800);
    assert!(ok, "emerge never ran:\n{}", r.text());
    assert!(r.text().contains(LEAVE_ALT), "TUI released the terminal before emerge ran");
    r.writer.write_all(&[0x03]).ok();
    let _ = r.wait_exit(10);
    assert!(r.cooked(), "terminal usable afterwards");
}


#[test]
fn slow_checks_never_delay_the_first_screen() {
    use std::io::Write;
    let mut r = start(&[]);
    // the two slow tools of a real Gentoo box: each takes 4 seconds. They are installed before the
    // first screen is requested; the binary only looks for them when its background checks start,
    // which happens right after start-up, so give them to the very first launch via a second run.
    let bin = r._dir.path().join("bin");
    for name in ["eselect", "glsa-check"] {
        let p = bin.join(name);
        std::fs::write(&p, "#!/bin/sh\nexec /bin/sleep 4\n").unwrap();
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    r.writer.write_all(b"\x1b").ok();
    let _ = r.wait_exit(10);
    // second launch with the slow tools already in place
    let mut r2 = start_with_bin(&bin);
    let t = std::time::Instant::now();
    assert!(r2.wait_for("Select:", 15), "{}", r2.text());
    assert!(t.elapsed() < std::time::Duration::from_millis(2500), "first screen took {:?}", t.elapsed());
    assert!(r2.text().contains("Checking system"), "status shows background work");
    // results arrive later without any input (the terminal diff-draws, so match a fragment)
    assert!(r2.wait_for("vailable", 15), "{}", r2.text());
    r2.writer.write_all(b"\x1b").unwrap();
    assert_eq!(r2.wait_exit(10), Some(0));
}
