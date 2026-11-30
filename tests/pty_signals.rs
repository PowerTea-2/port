//! Section 5: SIGWINCH reaches the PTY child; SIGTERM goes to the whole process group; nothing is orphaned.
use port_cli::runner::executor::Executor;
use port_cli::runner::pty::PtySession;
use std::time::{Duration, Instant};

fn wait_for(p: &std::path::Path, secs: u64) -> Option<String> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if let Ok(s) = std::fs::read_to_string(p) {
            if !s.trim().is_empty() {
                return Some(s);
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    None
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn spawn(script: &str) -> PtySession {
    let exec = Executor::with_path("/usr/bin:/bin");
    PtySession::spawn(&exec, "sh", &["-c".into(), script.into()], &[], 24, 80).unwrap()
}

#[test]
fn sigwinch_reaches_child_with_new_dimensions() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("dims");
    let mut s = spawn(&format!("trap 'stty size > {}' WINCH; echo ready; while :; do sleep 0.05; done", f.display()));
    let t = Instant::now();
    while !String::from_utf8_lossy(&s.drain()).contains("ready") && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    s.resize(31, 117);
    let got = wait_for(&f, 5).expect("child never saw SIGWINCH");
    assert_eq!(got.trim(), "31 117");
    s.terminate();
}

#[test]
fn term_reaches_whole_group_and_leaves_no_orphans() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("pid");
    let mut s = spawn(&format!("sleep 60 & echo $! > {}; wait", f.display()));
    let pid: i32 = wait_for(&f, 5).expect("no helper pid").trim().parse().unwrap();
    assert!(alive(pid));
    s.terminate();
    let t = Instant::now();
    while !s.finished() && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(s.finished(), "child did not exit after SIGTERM");
    // the grandchild is gone (zombie reaping aside): not running any more
    let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    assert!(state.is_empty() || state.split(") ").nth(1).map_or(false, |r| r.starts_with('Z')), "orphan still running: {state}");
}

#[test]
fn ctrl_z_is_not_forwarded_to_the_child() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("got");
    let mut s = spawn(&format!("stty raw -echo; head -c 2 > {}; echo done", f.display()));
    std::thread::sleep(Duration::from_millis(300));
    assert!(s.write(&[b'a', 0x1a, b'b']));
    let got = wait_for(&f, 5).expect("no input");
    assert_eq!(got.as_bytes(), b"ab");
    s.terminate();
}
