//! PTY-backed child processes: a reusable session, a headless collector
//! (tests / non-tty), and a transparent terminal relay (the safe fallback).
use super::executor::Executor;
use super::logging::SessionLog;
use super::term::LineAssembler;
use anyhow::{anyhow, Context, Result};
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{IsTerminal, Read, Write};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const EXIT_GRACE: Duration = Duration::from_millis(800);

pub struct PtySession {
    child: Box<dyn Child + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    rx: Receiver<Vec<u8>>,
    disconnected: bool,
    exit: Option<i32>,
    exit_at: Option<Instant>,
}

impl PtySession {
    pub fn spawn(exec: &Executor, program: &str, args: &[String], env: &[(String, String)], rows: u16, cols: u16) -> Result<Self> {
        let exe = exec
            .which(program)
            .ok_or_else(|| anyhow!("{program}: command not found"))?;
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: rows.max(2),
                cols: cols.max(20),
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("opening pty")?;
        let mut cmd = CommandBuilder::new(exe);
        cmd.args(args);
        if let Some(p) = exec.path_var() {
            cmd.env("PATH", p);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        if std::env::var_os("TERM").map_or(true, |t| t.is_empty() || t == "dumb") {
            cmd.env("TERM", "xterm-256color");
        }
        if let Ok(cwd) = std::env::current_dir() {
            cmd.cwd(cwd);
        }
        let child = pair.slave.spawn_command(cmd).context("spawning child")?;
        drop(pair.slave); // required so the reader sees EOF when the child exits
        let mut reader = pair.master.try_clone_reader().context("pty reader")?;
        let writer = pair.master.take_writer().context("pty writer")?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self {
            child,
            master: pair.master,
            writer,
            rx,
            disconnected: false,
            exit: None,
            exit_at: None,
        })
    }

    /// Non-blocking: everything the child printed since the last call.
    pub fn drain(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(c) => out.extend(c),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.disconnected = true;
                    break;
                }
            }
        }
        out
    }

    pub fn poll_exit(&mut self) -> Option<i32> {
        if self.exit.is_none() {
            if let Ok(Some(st)) = self.child.try_wait() {
                self.exit = Some(st.exit_code() as i32);
                self.exit_at = Some(Instant::now());
            }
        }
        self.exit
    }

    /// Child exited and its output is fully drained (or went quiet after exit).
    pub fn finished(&mut self) -> bool {
        self.poll_exit();
        match (self.exit, self.exit_at) {
            (Some(_), Some(t)) => self.disconnected || t.elapsed() > EXIT_GRACE,
            _ => false,
        }
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit
    }

    /// Writes to the child. Ctrl-Z is never forwarded (see `signals`); returns true if one was dropped.
    pub fn write(&mut self, bytes: &[u8]) -> bool {
        let (clean, dropped) = super::signals::filter_input(bytes);
        let _ = self.writer.write_all(&clean);
        let _ = self.writer.flush();
        dropped
    }

    /// Sends `sig` to the child's whole process group (the child is a session leader, so its
    /// group id equals its pid), so helpers such as compilers receive it too.
    pub fn signal_group(&self, sig: i32) {
        if let Some(pid) = self.child.process_id() {
            // SAFETY: plain signal delivery to the child we spawned.
            unsafe {
                if libc::killpg(pid as i32, sig) != 0 {
                    libc::kill(pid as i32, sig);
                }
            }
        }
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        let _ = self.master.resize(PtySize {
            rows: rows.max(2),
            cols: cols.max(20),
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    pub fn terminate(&mut self) {
        self.signal_group(libc::SIGTERM);
    }

    /// Called when `port` itself got SIGTERM/SIGHUP: forward it and keep waiting for the child.
    pub fn forward_termination(&mut self) {
        eprintln!("\r\nport: received a termination signal; asked emerge to stop and waiting for it (port never abandons a running emerge).");
        self.terminate();
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

#[derive(Debug, Clone)]
pub struct PtyResult {
    pub code: i32,
    /// ANSI-stripped output lines (bounded).
    pub lines: Vec<String>,
    /// True when Portage printed "Quitting." (user answered No at --ask).
    pub declined: bool,
}

impl PtyResult {
    fn from_assembler(code: i32, a: &LineAssembler, declined: bool) -> Self {
        Self {
            code,
            lines: a.lines().iter().cloned().collect(),
            declined,
        }
    }
}

fn is_decline_line(l: &str) -> bool {
    let t = l.trim();
    t == "Quitting." || t.ends_with("Quitting.")
}

/// Runs a command in a PTY without any stdin or display; collects output.
pub fn run_headless(
    exec: &Executor,
    program: &str,
    args: &[String],
    env: &[(String, String)],
    log: Option<&mut SessionLog>,
) -> Result<PtyResult> {
    run_headless_watch(exec, program, args, env, log, &mut |_| {})
}

/// `run_headless` that also hands every finished line, and the line being written (progress
/// counters rewritten with `\r`), to `watch` as the output arrives.
pub fn run_headless_watch(
    exec: &Executor,
    program: &str,
    args: &[String],
    env: &[(String, String)],
    mut log: Option<&mut SessionLog>,
    watch: &mut dyn FnMut(&str),
) -> Result<PtyResult> {
    let mut s = PtySession::spawn(exec, program, args, env, 40, 120)?;
    let mut asm = LineAssembler::new(5000);
    let mut declined = false;
    loop {
        if super::signals::take_term() {
            s.forward_termination();
        }
        let data = s.drain();
        if !data.is_empty() {
            if let Some(l) = log.as_deref_mut() {
                l.write_raw(&data);
            }
            for line in asm.feed(&data) {
                declined |= is_decline_line(&line);
                watch(&line);
            }
            if !asm.partial().is_empty() {
                watch(asm.partial());
            }
        }
        if s.finished() {
            let tail = s.drain();
            if !tail.is_empty() {
                if let Some(l) = log.as_deref_mut() {
                    l.write_raw(&tail);
                }
                for line in asm.feed(&tail) {
                    declined |= is_decline_line(&line);
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let code = s.exit_code().unwrap_or(1);
    Ok(PtyResult::from_assembler(code, &asm, declined))
}

use super::tty::RawGuard;

fn stdin_ready(timeout_ms: i32) -> bool {
    let mut fds = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd on the stack.
    unsafe { libc::poll(&mut fds, 1, timeout_ms) > 0 && fds.revents & libc::POLLIN != 0 }
}

/// Transparent relay: the child gets a PTY of our size, its bytes go to our
/// stdout untouched, our keystrokes go to the child. This is the fallback
/// when the compact UI cannot (or should not) be used.
pub fn run_relay(
    exec: &Executor,
    program: &str,
    args: &[String],
    env: &[(String, String)],
    mut log: Option<&mut SessionLog>,
) -> Result<PtyResult> {
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !interactive {
        // No terminal to relay to: collect and replay output.
        let r = run_headless(exec, program, args, env, log)?;
        let mut out = std::io::stdout();
        for l in &r.lines {
            let _ = writeln!(out, "{l}");
        }
        return Ok(r);
    }
    let (cols, rows) = super::tty::size().unwrap_or((120, 40));
    let mut s = PtySession::spawn(exec, program, args, env, rows, cols)?;
    let _raw = RawGuard::new();
    let mut asm = LineAssembler::new(2000);
    let mut declined = false;
    let mut size = (cols, rows);
    let mut out = std::io::stdout();
    let mut notified_suspend = false;
    loop {
        if super::signals::take_term() {
            s.forward_termination();
        }
        let data = s.drain();
        if !data.is_empty() {
            let _ = out.write_all(&data);
            let _ = out.flush();
            if let Some(l) = log.as_deref_mut() {
                l.write_raw(&data);
            }
            for line in asm.feed(&data) {
                declined |= is_decline_line(&line);
            }
        }
        if s.finished() {
            break;
        }
        if stdin_ready(15) {
            let mut buf = [0u8; 1024];
            // SAFETY: reading into a valid buffer from fd 0.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 && s.write(&buf[..n as usize]) && !notified_suspend {
                notified_suspend = true;
                let _ = write!(out, "\r\n{}\r\n", super::signals::SUSPEND_NOTICE);
                let _ = out.flush();
            }
        }
        let winch = super::signals::take_winch();
        if let Ok(now) = super::tty::size() {
            if winch || now != size {
                size = now;
                s.resize(now.1, now.0);
            }
        }
    }
    let code = s.exit_code().unwrap_or(1);
    Ok(PtyResult::from_assembler(code, &asm, declined))
}
