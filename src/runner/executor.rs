//! Process execution. Always argument vectors — never `sh -c`.
use std::ffi::OsString;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Exited(i32),
    Signaled(i32),
}

impl RunOutcome {
    /// Shell-style exit code (128+signal for signals).
    pub fn code(self) -> i32 {
        match self {
            RunOutcome::Exited(c) => c,
            RunOutcome::Signaled(s) => 128 + s,
        }
    }
    pub fn success(self) -> bool {
        self == RunOutcome::Exited(0)
    }
    pub fn from_status(s: ExitStatus) -> Self {
        match (s.code(), s.signal()) {
            (Some(c), _) => RunOutcome::Exited(c),
            (None, Some(sig)) => RunOutcome::Signaled(sig),
            _ => RunOutcome::Exited(1),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Captured {
    pub outcome: RunOutcome,
    pub stdout: String,
    pub stderr: String,
}

/// Directories root resolves Portage tools from. Never `$PATH`, never an environment variable.
pub const TRUSTED_BIN_DIRS: [&str; 4] = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"];
/// `PATH` given to children of a root `port`.
pub const TRUSTED_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

fn running_as_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[derive(Debug, Clone, Default)]
pub struct Executor {
    path_override: Option<OsString>,
}

impl Executor {
    pub fn new() -> Self {
        // Test builds only (feature `test-shims`): let an end-to-end test point the real binary at fake tools.
        #[cfg(feature = "test-shims")]
        if let Some(p) = std::env::var_os("PORT_TEST_PATH") {
            return Self::with_path(p);
        }
        Self::default()
    }

    /// Search PATH replacement: fake-tool shims for tests. Compiled only for tests or with the
    /// `test-shims` cargo feature, so a release binary can never be pointed at other executables.
    #[cfg(any(test, feature = "test-shims"))]
    pub fn with_path<S: Into<OsString>>(path: S) -> Self {
        Self {
            path_override: Some(path.into()),
        }
    }

    pub fn path_var(&self) -> Option<&OsString> {
        self.path_override.as_ref()
    }

    pub fn which(&self, program: &str) -> Option<PathBuf> {
        if program.contains('/') {
            let p = PathBuf::from(program);
            if running_as_root() && self.path_override.is_none() && !TRUSTED_BIN_DIRS.iter().any(|d| p.parent() == Some(Path::new(d))) {
                return None;
            }
            return is_executable(&p).then_some(p);
        }
        if let Some(path) = self.path_override.clone() {
            return std::env::split_paths(&path).map(|d| d.join(program)).find(|p| is_executable(p));
        }
        if running_as_root() {
            // Under sudo the environment and config are user-influenced: fixed absolute paths only.
            return TRUSTED_BIN_DIRS.iter().map(|d| Path::new(d).join(program)).find(|p| is_executable(p));
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|d| d.join(program))
            .find(|p| is_executable(p))
    }

    /// A configured `Command` (trusted binary resolution, sanitized PATH) for callers that need to tweak it.
    pub fn command_for(&self, program: &str, args: &[String]) -> io::Result<Command> {
        self.command(program, args)
    }

    fn command(&self, program: &str, args: &[String]) -> io::Result<Command> {
        let exe = self.which(program).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("{program}: command not found"))
        })?;
        let mut c = Command::new(exe);
        c.args(args);
        if let Some(p) = &self.path_override {
            c.env("PATH", p);
        } else if running_as_root() {
            c.env("PATH", TRUSTED_PATH);
        }
        Ok(c)
    }

    /// Runs to completion capturing stdout/stderr; stdin is closed.
    pub fn capture(&self, program: &str, args: &[String]) -> io::Result<Captured> {
        let _timed = Timed::start(program, args);
        let out = self
            .command(program, args)?
            .stdin(Stdio::null())
            .output()?;
        Ok(Captured {
            outcome: RunOutcome::from_status(out.status),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Like `capture` but kills the child after `timeout` and returns `ErrorKind::TimedOut`.
    pub fn capture_timeout(&self, program: &str, args: &[String], timeout: std::time::Duration) -> io::Result<Captured> {
        let _timed = Timed::start(program, args);
        use std::io::Read;
        let mut child = self
            .command(program, args)?
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (Some(mut so), Some(mut se)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("no pipes to the child"));
        };
        let t_out = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = so.read_to_end(&mut b);
            b
        });
        let t_err = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = se.read_to_end(&mut b);
            b
        });
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(st) = child.try_wait()? {
                break st;
            }
            if start.elapsed() >= timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(io::ErrorKind::TimedOut, format!("{program}: timed out after {}s", timeout.as_secs())));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        Ok(Captured {
            outcome: RunOutcome::from_status(status),
            stdout: String::from_utf8_lossy(&t_out.join().unwrap_or_default()).into_owned(),
            stderr: String::from_utf8_lossy(&t_err.join().unwrap_or_default()).into_owned(),
        })
    }

    /// Like `capture`, with extra environment variables for the child only.
    pub fn capture_env(&self, program: &str, args: &[String], env: &[(String, String)]) -> io::Result<Captured> {
        let _timed = Timed::start(program, args);
        let mut cmd = self.command(program, args)?;
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.stdin(Stdio::null()).output()?;
        Ok(Captured {
            outcome: RunOutcome::from_status(out.status),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Runs with the terminal inherited unchanged (true native behaviour).
    /// SIGINT is ignored in `port` while waiting; the child still receives it.
    pub fn run_inherit(&self, program: &str, args: &[String]) -> io::Result<RunOutcome> {
        let mut cmd = self.command(program, args)?;
        // SAFETY: signal() with SIG_IGN/restore is process-local.
        let prev = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
        let res = cmd.status();
        unsafe {
            libc::signal(libc::SIGINT, prev);
        }
        res.map(RunOutcome::from_status)
    }
}

pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// `PORT_TIMING=1`: every captured external command reports its wall time on stderr when it ends,
/// so slow tools (Python start-up) show up in measurements. Costs one env lookup otherwise.
struct Timed {
    label: Option<String>,
    t0: std::time::Instant,
}

impl Timed {
    fn start(program: &str, args: &[String]) -> Self {
        let label = crate::timing::on().then(|| format!("{program} {}", args.join(" ")));
        Timed { label, t0: std::time::Instant::now() }
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some(l) = &self.label {
            eprintln!("[timing] external {:>6} ms  {l}", self.t0.elapsed().as_millis());
        }
    }
}
