//! Read-only startup checks run on worker threads with a per-task timeout.
//! Whitelist only (see `Task`): nothing here touches the vdb, world file, distfiles, PKGDIR or any
//! Portage lock, and no task may start a write-capable command (`is_read_only` guards every argv).
//! Workers are plain threads that live only while `port` runs; a worker that panics or hangs yields
//! `Unavailable` and never affects the main operation. Not used before raw-emerge, passthroughs,
//! --version, --help or completion. (Design note: `std::thread` rather than tokio: these are a handful
//! of short blocking calls, so an async runtime would add a dependency without a benefit.)
use crate::backend::eix::{index_state, IndexState};
use crate::config::Config;
use crate::runner::executor::Executor;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Checked and nothing to report.
    Clean,
    /// Checked and there is something to do (`detail` says what).
    Attention,
    /// Could not be checked (missing tool, failure, timeout). Never presented as a fact.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub task: Task,
    pub state: State,
    pub detail: String,
    /// A number for facts with a count (unread news, pending files, ...).
    pub count: Option<u64>,
    /// How long the check took (shown by `port doctor --timings`-style diagnostics and PORT_TIMING).
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    EixIndex,
    News,
    PendingConfig,
    DiskSpace,
    PreservedLibs,
    Glsa,
}

pub const WHITELIST: [Task; 6] = [Task::EixIndex, Task::News, Task::PendingConfig, Task::DiskSpace, Task::PreservedLibs, Task::Glsa];

/// Free space below which `DiskSpace` asks for attention.
pub const LOW_DISK_BYTES: u64 = 5 * 1024 * 1024 * 1024;

impl Task {
    pub fn name(self) -> &'static str {
        match self {
            Task::EixIndex => "eix index",
            Task::News => "Gentoo news",
            Task::PendingConfig => "Config updates",
            Task::DiskSpace => "Disk space",
            Task::PreservedLibs => "Preserved libraries",
            Task::Glsa => "Security advisories",
        }
    }
    /// The subprocess this task runs, if any (filesystem-only tasks return None).
    pub fn argv(self) -> Option<Vec<String>> {
        let v = |a: &[&str]| Some(a.iter().map(|s| s.to_string()).collect());
        match self {
            Task::News => v(&["eselect", "news", "count", "new"]),
            Task::Glsa => v(&["glsa-check", "--list", "affected"]),
            _ => None,
        }
    }
}

/// True only for commands that cannot change Portage state.
pub fn is_read_only(argv: &[String]) -> bool {
    let a: Vec<&str> = argv.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["eselect", "news", "count" | "list", ..] => true,
        ["glsa-check", rest @ ..] => !rest.is_empty() && rest.iter().all(|x| matches!(*x, "--list" | "-l" | "affected" | "new" | "all")),
        ["portageq", "envvar", ..] => true,
        ["emlop", ..] => !a.iter().any(|x| matches!(*x, "--sync" | "--unmerge")),
        ["emerge", rest @ ..] => rest.iter().any(|x| matches!(*x, "--pretend" | "-p" | "--info" | "--version")) && !rest.iter().any(|x| matches!(*x, "--sync" | "--unmerge" | "-C" | "--depclean" | "-c" | "--update" | "-u" | "--ask" | "-a")),
        _ => false,
    }
}

pub fn free_bytes(p: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    // SAFETY: c is a valid C string; st is a plain output struct.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
}

fn run_task(task: Task, cfg: &Config, exec: &Executor, timeout: Duration) -> Fact {
    let fact = |state, detail: String, count| Fact { task, state, detail, count, elapsed_ms: 0 };
    let unavailable = |why: String| fact(State::Unavailable, why, None);
    match task {
        Task::EixIndex => {
            if exec.which("eix").is_none() {
                return unavailable("eix not installed".into());
            }
            match index_state(&cfg.paths.eix_cache, &cfg.paths.repos_dir) {
                IndexState::Fresh => fact(State::Clean, "up to date".into(), None),
                s => fact(State::Attention, crate::backend::eix::stale_hint(&s).unwrap_or_default(), None),
            }
        }
        Task::News => {
            let argv = task.argv().unwrap();
            if exec.which(&argv[0]).is_none() {
                return unavailable("eselect not installed".into());
            }
            match exec.capture_timeout(&argv[0], &argv[1..], timeout) {
                Ok(r) if r.outcome.success() => match r.stdout.trim().parse::<u64>() {
                    Ok(0) => fact(State::Clean, "no unread items".into(), Some(0)),
                    Ok(n) => fact(State::Attention, format!("{n} unread: run `eselect news read`"), Some(n)),
                    Err(_) => unavailable("unreadable eselect output".into()),
                },
                Ok(r) => unavailable(format!("eselect failed (exit {})", r.outcome.code())),
                Err(e) => unavailable(e.to_string()),
            }
        }
        Task::PendingConfig => {
            let n = crate::workflow::clean_report::pending_cfg_files(&cfg.paths.etc_dir, 6).len() as u64;
            if n == 0 { fact(State::Clean, "none pending".into(), Some(0)) } else { fact(State::Attention, format!("{n} pending: run dispatch-conf"), Some(n)) }
        }
        Task::DiskSpace => {
            let mut low = Vec::new();
            let mut seen = false;
            for (label, p) in [("distfiles", &cfg.paths.distdir), ("build dir", &cfg.paths.portage_tmpdir)] {
                if let Some(b) = free_bytes(p) {
                    seen = true;
                    if b < LOW_DISK_BYTES {
                        low.push(format!("{label} {} free", crate::workflow::clean_report::human(b)));
                    }
                }
            }
            if !seen { unavailable("cannot stat the Portage directories".into()) } else if low.is_empty() { fact(State::Clean, "enough free space".into(), None) } else { fact(State::Attention, low.join(", "), None) }
        }
        Task::PreservedLibs => match std::fs::read_to_string(&cfg.paths.preserved_libs_registry) {
            Ok(t) if t.trim().len() > 2 && t.trim() != "{}" => fact(State::Attention, "registry not empty: run `sudo port clean --preserved`".into(), None),
            Ok(_) => fact(State::Clean, "none recorded".into(), Some(0)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fact(State::Clean, "none recorded".into(), Some(0)),
            Err(e) => unavailable(e.to_string()),
        },
        Task::Glsa => {
            let argv = task.argv().unwrap();
            if exec.which(&argv[0]).is_none() {
                return unavailable("glsa-check not installed (app-portage/gentoolkit)".into());
            }
            match exec.capture_timeout(&argv[0], &argv[1..], timeout) {
                Ok(r) if r.outcome.success() => {
                    // advisory ids look like 202401-01
                    let n = r.stdout.lines().filter(|l| { let t = l.trim_start(); t.len() > 9 && t.as_bytes()[..6].iter().all(u8::is_ascii_digit) && t.as_bytes()[6] == b'-' }).count() as u64;
                    if n == 0 { fact(State::Clean, "none affecting this system".into(), Some(0)) } else { fact(State::Attention, format!("{n} affecting this system: run `port security`"), Some(n)) }
                }
                Ok(r) => unavailable(format!("glsa-check failed (exit {})", r.outcome.code())),
                Err(e) => unavailable(e.to_string()),
            }
        }
    }
}

/// Runs the whitelist in parallel. Returns one fact per task, in whitelist order. Never blocks
/// longer than `timeout` plus a small margin: late or panicking workers become `Unavailable`.
pub fn run_all(cfg: &Config, exec: &Executor, timeout: Duration) -> Vec<Fact> {
    run_tasks(&WHITELIST, cfg, exec, timeout)
}

pub fn run_tasks(tasks: &[Task], cfg: &Config, exec: &Executor, timeout: Duration) -> Vec<Fact> {
    let (tx, rx) = channel();
    for (i, t) in tasks.iter().copied().enumerate() {
        if let Some(argv) = t.argv() {
            debug_assert!(is_read_only(&argv), "{argv:?} is not read-only");
            if !is_read_only(&argv) {
                continue; // never run anything outside the read-only whitelist
            }
        }
        let (tx, cfg, exec) = (tx.clone(), cfg.clone(), exec.clone());
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_task(t, &cfg, &exec, timeout))).map(|mut f| {
                f.elapsed_ms = t0.elapsed().as_millis() as u64;
                f
            });
            let _ = tx.send((i, r.ok()));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout + Duration::from_millis(250);
    let mut slots: Vec<Option<Fact>> = vec![None; tasks.len()];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok((i, Some(f))) => slots[i] = Some(f),
            Ok((_, None)) => {}
            Err(_) => break,
        }
    }
    tasks
        .iter()
        .zip(slots)
        .map(|(t, f)| f.unwrap_or(Fact { task: *t, state: State::Unavailable, detail: "unavailable".into(), count: None, elapsed_ms: 0 }))
        .collect()
}

/// One line for the dashboard header: only checked facts with something to say; unavailable
/// tasks are mentioned as such and never turned into claims.
pub fn summary_line(facts: &[Fact]) -> String {
    let mut parts: Vec<String> = facts.iter().filter(|f| f.state == State::Attention).map(|f| format!("{}: {}", f.task.name(), f.detail)).collect();
    let n = facts.iter().filter(|f| f.state == State::Unavailable).count();
    if n > 0 {
        parts.push(format!("{n} check(s) unavailable"));
    }
    if parts.is_empty() { "Preflight: all checks clean".into() } else { format!("Preflight: {}", parts.join(" · ")) }
}

/// Cached results for slow checks (advisories take seconds: `glsa-check` starts Python and scans the
/// package database). A fresh cache entry is used at startup; a stale one triggers a background refresh.
pub const CACHE_TTL_SECS: u64 = 6 * 3600;

fn cache_file(state: &std::path::Path, t: Task) -> std::path::PathBuf {
    state.join(format!("preflight-{}.cache", match t { Task::Glsa => "glsa", Task::News => "news", _ => "other" }))
}

/// `ts|count|detail` for an Attention/Clean fact; Unavailable results are never cached.
pub fn cache_store(state: &std::path::Path, f: &Fact, now: u64) {
    if f.state == State::Unavailable || f.task != Task::Glsa {
        return;
    }
    let line = format!("{now}|{}|{}|{}", if f.state == State::Clean { "clean" } else { "attention" }, f.count.map_or(String::new(), |c| c.to_string()), f.detail.replace('\n', " "));
    if let Some(d) = state.parent().map(|_| state) {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(cache_file(state, f.task), line);
}

pub fn cache_load(state: &std::path::Path, t: Task, now: u64) -> Option<Fact> {
    let text = std::fs::read_to_string(cache_file(state, t)).ok()?;
    let mut it = text.trim_end().splitn(4, '|');
    let ts: u64 = it.next()?.parse().ok()?;
    let st = match it.next()? {
        "clean" => State::Clean,
        "attention" => State::Attention,
        _ => return None,
    };
    let count = it.next()?.parse().ok();
    let detail = it.next()?.to_string();
    (now.saturating_sub(ts) < CACHE_TTL_SECS && ts <= now + 60).then(|| Fact {
        task: t,
        state: st,
        detail: format!("{detail} (checked {} ago)", crate::extras::hms(now - ts).replace(" 00m", "").trim()),
        count,
        elapsed_ms: 0,
    })
}

/// Starts every whitelisted check on its own thread and returns a channel that yields each fact as
/// soon as it is ready. Nothing blocks the caller. Slow advisory results come from the cache when fresh.
pub fn spawn_all(cfg: &Config, exec: &Executor, timeout: Duration, state_dir: std::path::PathBuf) -> (std::sync::mpsc::Receiver<Fact>, usize) {
    let (tx, rx) = channel();
    let now = crate::runner::logging::now_secs_pub();
    for t in WHITELIST {
        let (tx, cfg, exec, state) = (tx.clone(), cfg.clone(), exec.clone(), state_dir.clone());
        std::thread::spawn(move || {
            if t == Task::Glsa {
                if let Some(f) = cache_load(&state, t, now) {
                    let _ = tx.send(f);
                    return;
                }
            }
            let t0 = Instant::now();
            let fact = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_task(t, &cfg, &exec, timeout)))
                .map(|mut f| {
                    f.elapsed_ms = t0.elapsed().as_millis() as u64;
                    f
                })
                .unwrap_or(Fact { task: t, state: State::Unavailable, detail: "unavailable".into(), count: None, elapsed_ms: 0 });
            cache_store(&state, &fact, crate::runner::logging::now_secs_pub());
            let _ = tx.send(fact);
        });
    }
    (rx, WHITELIST.len())
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn cache_roundtrip_expiry_and_never_caches_unavailable() {
        let d = tempfile::tempdir().unwrap();
        let f = Fact { task: Task::Glsa, state: State::Attention, detail: "2 affecting this system".into(), count: Some(2), elapsed_ms: 5000 };
        cache_store(d.path(), &f, 1000);
        let g = cache_load(d.path(), Task::Glsa, 1000 + 600).unwrap();
        assert_eq!((g.state.clone(), g.count), (State::Attention, Some(2)));
        assert!(g.detail.contains("2 affecting") && g.detail.contains("checked"));
        assert!(cache_load(d.path(), Task::Glsa, 1000 + CACHE_TTL_SECS + 1).is_none(), "expired");
        let u = Fact { task: Task::Glsa, state: State::Unavailable, detail: "x".into(), count: None, elapsed_ms: 0 };
        let d2 = tempfile::tempdir().unwrap();
        cache_store(d2.path(), &u, 1);
        assert!(cache_load(d2.path(), Task::Glsa, 2).is_none());
        assert!(cache_load(d.path(), Task::News, 1100).is_none(), "only advisories are cached");
    }
}
