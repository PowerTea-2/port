//! Phase 2: `port` is the plain CLI and never starts a full-screen interface; `portui` is the
//! dashboard. Both binaries share every subcommand.
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const ALT_SCREEN: &str = "\x1b[?1049h";

fn port() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_port"));
    c.env("NO_COLOR", "1").env("HOME", std::env::temp_dir());
    c
}

#[test]
fn bare_port_without_a_terminal_prints_help_and_exits_zero() {
    let out = port().stdin(Stdio::null()).stdout(Stdio::piped()).output().unwrap();
    assert!(out.status.success());
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("Usage: port") && t.contains("portui"), "{t}");
    assert!(!t.contains(ALT_SCREEN));
}

#[test]
fn bare_port_on_a_terminal_is_a_numbered_menu_not_a_tui() {
    let pair = native_pty_system().openpty(PtySize { rows: 40, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_port"));
    cmd.env("HOME", dir.path());
    cmd.env("TERM", "xterm-256color");
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n) = reader.read(&mut b) {
            if n == 0 || tx.send(b[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end && !String::from_utf8_lossy(&seen).contains("> ") {
        if let Ok(b) = rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(b);
        }
    }
    let t = String::from_utf8_lossy(&seen).into_owned();
    assert!(t.contains(" 1. Update system") && t.contains("portui"), "{t}");
    assert!(!t.contains(ALT_SCREEN), "port must not enter the alternate screen");
    writer.write_all(b"q\r").unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let code = loop {
        if let Ok(Some(st)) = child.try_wait() {
            break Some(st.exit_code());
        }
        if Instant::now() > end {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(code, Some(0));
}

#[test]
fn completions_and_help_use_each_binary_name() {
    let out = port().args(["completions", "bash"]).output().unwrap();
    let t = String::from_utf8_lossy(&out.stdout);
    assert!(t.contains("_port()") && !t.contains("_portui()"), "port completions");
    #[cfg(feature = "tui")]
    {
        let out = Command::new(env!("CARGO_BIN_EXE_portui")).args(["completions", "bash"]).output().unwrap();
        let t = String::from_utf8_lossy(&out.stdout);
        assert!(t.contains("_portui()"), "portui completions");
        let h = Command::new(env!("CARGO_BIN_EXE_portui")).arg("--help").output().unwrap();
        assert!(String::from_utf8_lossy(&h.stdout).contains("Usage: portui"));
        let m = Command::new(env!("CARGO_BIN_EXE_portui")).arg("man").output().unwrap();
        assert!(String::from_utf8_lossy(&m.stdout).contains("portui"));
    }
}
