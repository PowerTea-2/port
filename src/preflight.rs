//! Read-only startup checks run on worker threads with a per-task timeout.
//! Whitelist only (see `Task`): nothing here touches the vdb, world file, distfiles, PKGDIR or any
//! Portage lock, and no task may start a write-capable command (`is_read_only` guards every argv).
//! Workers are plain threads that live only while `port` runs; a worker that hangs yields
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
    /// A cached value whose inputs changed: shown at once, replaced when the refresh finishes.
    pub provisional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    EixIndex,
    News,
    PendingConfig,
    DiskSpace,
    PreservedLibs,
    Glsa,
    /// Installed packages with a newer version (eix -u): a count for the dashboard.
    Updates,
}

pub const WHITELIST: [Task; 7] = [Task::EixIndex, Task::News, Task::PendingConfig, Task::DiskSpace, Task::PreservedLibs, Task::Glsa, Task::Updates];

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
            Task::Updates => "Updates",
        }
    }
    /// The subprocess this task runs, if any (filesystem-only tasks return None).
    pub fn argv(self) -> Option<Vec<String>> {
        let v = |a: &[&str]| Some(a.iter().map(|s| s.to_string()).collect());
        match self {
            Task::News => v(&["eselect", "news", "count", "new"]),
            Task::Glsa => v(&["glsa-check", "--list", "affected"]),
            Task::Updates => v(&["eix", "-u", "--only-names"]),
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
        ["eix", rest @ ..] => rest.iter().all(|x| matches!(*x, "-u" | "--only-names" | "--xml")),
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
    let fact = |state, detail: String, count| Fact { task, state, detail, count, elapsed_ms: 0, provisional: false };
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
            let Some(argv) = task.argv() else { return unavailable("no command".into()) };
            if exec.which(&argv[0]).is_none() {
                return unavailable("eselect not installed".into());
            }
            match exec.capture_timeout(&argv[0], &argv[1..], timeout) {
                Ok(r) if r.outcome.success() => match r.stdout.trim().parse::<u64>() {
                    Ok(0) => fact(State::Clean, "no unread items".into(), Some(0)),
                    Ok(n) => fact(State::Attention, format!("{n} unread: `sudo port news read`"), Some(n)),
                    Err(_) => unavailable("unreadable eselect output".into()),
                },
                Ok(r) => unavailable(format!("eselect failed (exit {})", r.outcome.code())),
                Err(e) => unavailable(e.to_string()),
            }
        }
        Task::PendingConfig => {
            let n = crate::workflow::clean_report::pending_cfg_files(&cfg.paths.etc_dir, 6).len() as u64;
            if n == 0 { fact(State::Clean, "none pending".into(), Some(0)) } else { fact(State::Attention, format!("{n} pending: `sudo port etc`"), Some(n)) }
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
        Task::Updates => {
            // port's index when it is fresh: no subprocess. Read-only here: never rebuilt.
            if let Some(l) = crate::index::open_fresh(cfg, exec, u32::MAX) {
                let installed = crate::backend::vdb::scan_names(&cfg.paths.vdb);
                return match crate::commands::updates_from(&crate::index::installed_candidates(&l, &installed)).len() as u64 {
                    0 => fact(State::Clean, "none found".into(), Some(0)),
                    n => fact(State::Attention, format!("{n} available: `port updates`"), Some(n)),
                };
            }
            let Some(argv) = task.argv() else { return unavailable("no command".into()) };
            if exec.which(&argv[0]).is_none() {
                return unavailable("eix not installed".into());
            }
            match exec.capture_timeout(&argv[0], &argv[1..], timeout) {
                // eix exits 1 when nothing matches
                Ok(r) if r.outcome.code() <= 1 => match r.stdout.lines().filter(|l| l.contains('/')).count() as u64 {
                    0 => fact(State::Clean, "none found".into(), Some(0)),
                    n => fact(State::Attention, format!("{n} available: `port updates`"), Some(n)),
                },
                Ok(r) => unavailable(format!("eix failed (exit {})", r.outcome.code())),
                Err(e) => unavailable(e.to_string()),
            }
        }
        Task::Glsa => {
            let Some(argv) = task.argv() else { return unavailable("no command".into()) };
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
/// longer than `timeout` plus a small margin: every external call is bounded by `capture_timeout`.
/// (Release builds use `panic = "abort"`, so a panicking worker ends the program; the panic hook
/// restores the terminal. Workers therefore return errors as facts and never unwrap.)
pub fn run_all(cfg: &Config, exec: &Executor, timeout: Duration) -> Vec<Fact> {
    run_tasks(&WHITELIST, cfg, exec, timeout)
}

pub fn run_tasks(tasks: &[Task], cfg: &Config, exec: &Executor, timeout: Duration) -> Vec<Fact> {
    use crate::scheduler::{run_all, Class, Job};
    let jobs: Vec<Job<'_, Fact>> = tasks
        .iter()
        .copied()
        .map(|t| {
            Job::new(t.name(), Class::ReadOnly, move || {
                let unavailable = |why: &str| Fact { task: t, state: State::Unavailable, detail: why.into(), count: None, elapsed_ms: 0, provisional: false };
                if let Some(argv) = t.argv() {
                    debug_assert!(is_read_only(&argv), "{argv:?} is not read-only");
                    if !is_read_only(&argv) {
                        return unavailable("not read-only"); // never run anything outside the whitelist
                    }
                }
                let t0 = Instant::now();
                let mut f = run_task(t, cfg, exec, timeout);
                f.elapsed_ms = t0.elapsed().as_millis() as u64;
                f
            })
        })
        .collect();
    run_all(jobs)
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

/// Cached results for the slow checks (advisories and news start Python: seconds). A cached value
/// is keyed on what the result depends on, not on its age:
///
/// - advisories: the GLSA directory of the repository and the installed-package database;
/// - news: the news directories of the repositories and the news read/skip state.
///
/// When the key still matches, the value is current and no command runs. When it does not, the old
/// value is shown at once (labelled "as of HH:MM") and refreshed in the background
/// (stale-while-revalidate).
pub fn cached(t: Task) -> bool {
    matches!(t, Task::Glsa | Task::News)
}

fn mtime_ns(p: &std::path::Path) -> u128 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
}

/// Newest mtime of `dir` and its direct subdirectories (adding or removing a package changes its
/// category directory in the vdb).
fn tree_mtime(dir: &std::path::Path) -> u128 {
    let own = mtime_ns(dir);
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| mtime_ns(&e.path())).fold(own, u128::max)
}

/// What the cached result of `t` depends on, as a short string; `None` for uncached tasks.
pub fn input_key(t: Task, cfg: &Config) -> Option<String> {
    let repos: Vec<std::path::PathBuf> = std::fs::read_dir(&cfg.paths.repos_dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    match t {
        Task::Glsa => {
            let glsa: u128 = repos.iter().map(|r| mtime_ns(&r.join("metadata/glsa"))).max().unwrap_or(0);
            Some(format!("glsa={glsa};vdb={}", tree_mtime(&cfg.paths.vdb)))
        }
        Task::News => {
            let news: u128 = repos.iter().map(|r| tree_mtime(&r.join("metadata/news"))).max().unwrap_or(0);
            // /var/lib/gentoo/news: read/unread/skip state, next to /var/lib/portage
            let state = cfg.paths.world_file.parent().and_then(|p| p.parent()).map(|p| p.join("gentoo/news")).unwrap_or_default();
            let read_state = std::fs::read_dir(&state).into_iter().flatten().flatten().map(|e| mtime_ns(&e.path())).fold(mtime_ns(&state), u128::max);
            Some(format!("news={news};state={read_state}"))
        }
        _ => None,
    }
}

fn cache_file(state: &std::path::Path, t: Task) -> std::path::PathBuf {
    state.join(format!("preflight-{}.cache", match t { Task::Glsa => "glsa", Task::News => "news", _ => "other" }))
}

/// `key|ts|state|count|detail` for a Clean/Attention fact; Unavailable results are never cached.
pub fn cache_store(state: &std::path::Path, f: &Fact, key: &str, now: u64) {
    if f.state == State::Unavailable || !cached(f.task) || key.contains('|') {
        return;
    }
    let line = format!("{key}|{now}|{}|{}|{}", if f.state == State::Clean { "clean" } else { "attention" }, f.count.map_or(String::new(), |c| c.to_string()), f.detail.replace('\n', " "));
    let _ = std::fs::create_dir_all(state);
    let tmp = cache_file(state, f.task).with_extension("tmp");
    if std::fs::write(&tmp, line).is_ok() {
        let _ = std::fs::rename(&tmp, cache_file(state, f.task));
    }
}

/// Local wall-clock `HH:MM` of an epoch time.
pub fn local_hm(ts: u64) -> String {
    let t = ts as libc::time_t;
    // SAFETY: localtime_r only writes into the zeroed struct we pass.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        let (_, _, _, h, m, _) = crate::runner::logging::civil_from_epoch(ts);
        return format!("{h:02}:{m:02} UTC");
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// The cached fact and whether it is current (its key matches `key`). A non-current fact is
/// marked provisional and labelled with the time it was checked.
pub fn cache_load(state: &std::path::Path, t: Task, key: &str) -> Option<(Fact, bool)> {
    let text = std::fs::read_to_string(cache_file(state, t)).ok()?;
    let mut it = text.trim_end().splitn(5, '|');
    let stored_key = it.next()?;
    let ts: u64 = it.next()?.parse().ok()?;
    let st = match it.next()? {
        "clean" => State::Clean,
        "attention" => State::Attention,
        _ => return None,
    };
    let count = it.next()?.parse().ok();
    let detail = it.next()?.to_string();
    let current = stored_key == key;
    let label = if current { format!("as of {}", local_hm(ts)) } else { format!("as of {}, refreshing…", local_hm(ts)) };
    Some((Fact { task: t, state: st, detail: format!("{detail} ({label})"), count, elapsed_ms: 0, provisional: !current }, current))
}

/// Blocking variant for CLI commands (`port check`): every task in parallel; cached tasks whose
/// input key still matches answer from the cache without running anything.
pub fn run_cached(tasks: &[Task], cfg: &Config, exec: &Executor, timeout: Duration, state_dir: &std::path::Path) -> Vec<Fact> {
    let mut out: Vec<Option<Fact>> = vec![None; tasks.len()];
    let mut to_run: Vec<(usize, Task, Option<String>)> = Vec::new();
    for (i, t) in tasks.iter().copied().enumerate() {
        let key = input_key(t, cfg);
        match key.as_deref().and_then(|k| cache_load(state_dir, t, k)) {
            Some((f, true)) => out[i] = Some(f),
            _ => to_run.push((i, t, key)),
        }
    }
    let ran = run_tasks(&to_run.iter().map(|(_, t, _)| *t).collect::<Vec<_>>(), cfg, exec, timeout);
    for ((i, _, key), f) in to_run.into_iter().zip(ran) {
        if let Some(k) = key {
            cache_store(state_dir, &f, &k, crate::runner::logging::now_secs_pub());
        }
        out[i] = Some(f);
    }
    out.into_iter().flatten().collect()
}

/// Starts every whitelisted check on its own thread and returns a channel that yields each fact as
/// soon as it is ready. Nothing blocks the caller. Cached checks answer from the cache: a current
/// entry ends the check, a stale one is sent as provisional and followed by the refreshed fact.
/// `expected` counts final (non-provisional) facts.
pub fn spawn_all(cfg: &Config, exec: &Executor, timeout: Duration, state_dir: std::path::PathBuf) -> (std::sync::mpsc::Receiver<Fact>, usize) {
    let (tx, rx) = channel();
    for t in WHITELIST {
        let (tx, cfg, exec, state) = (tx.clone(), cfg.clone(), exec.clone(), state_dir.clone());
        std::thread::spawn(move || {
            let _slot = crate::scheduler::acquire(crate::scheduler::Class::ReadOnly);
            let key = input_key(t, &cfg);
            if let Some(k) = &key {
                match cache_load(&state, t, k) {
                    Some((f, true)) => {
                        let _ = tx.send(f);
                        return;
                    }
                    Some((f, false)) => {
                        let _ = tx.send(f);
                    }
                    None => {}
                }
            }
            let t0 = Instant::now();
            let mut fact = run_task(t, &cfg, &exec, timeout);
            fact.elapsed_ms = t0.elapsed().as_millis() as u64;
            if let Some(k) = &key {
                // the inputs may have changed while the check ran: store under the key read before it
                cache_store(&state, &fact, k, crate::runner::logging::now_secs_pub());
            }
            let _ = tx.send(fact);
        });
    }
    (rx, WHITELIST.len())
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn cfg_in(root: &std::path::Path) -> Config {
        let mut c = Config::default();
        c.paths.repos_dir = root.join("repos");
        c.paths.vdb = root.join("vdb");
        c.paths.world_file = root.join("lib/portage/world");
        for d in ["repos/gentoo/metadata/glsa", "repos/gentoo/metadata/news/2026-01-01-x", "vdb/app-editors", "lib/gentoo/news"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        c
    }

    #[test]
    fn key_follows_inputs_not_age() {
        let d = tempfile::tempdir().unwrap();
        let cfg = cfg_in(d.path());
        let k1 = input_key(Task::Glsa, &cfg).unwrap();
        let n1 = input_key(Task::News, &cfg).unwrap();
        assert_eq!(input_key(Task::Glsa, &cfg).unwrap(), k1, "stable while nothing changes");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::create_dir_all(d.path().join("vdb/app-editors/vim-9.1")).unwrap();
        assert_ne!(input_key(Task::Glsa, &cfg).unwrap(), k1, "installing a package changes the advisory key");
        assert_eq!(input_key(Task::News, &cfg).unwrap(), n1, "but not the news key");
        std::fs::write(d.path().join("lib/gentoo/news/news-gentoo.unread"), "").unwrap();
        assert_ne!(input_key(Task::News, &cfg).unwrap(), n1, "reading news changes the news key");
        assert!(input_key(Task::DiskSpace, &cfg).is_none());
    }

    #[test]
    fn current_stale_and_never_unavailable() {
        let d = tempfile::tempdir().unwrap();
        let f = Fact { task: Task::Glsa, state: State::Attention, detail: "2 affecting this system".into(), count: Some(2), elapsed_ms: 5000, provisional: false };
        cache_store(d.path(), &f, "k1", 1000);
        let (g, cur) = cache_load(d.path(), Task::Glsa, "k1").unwrap();
        assert!(cur && !g.provisional);
        assert_eq!((g.state.clone(), g.count), (State::Attention, Some(2)));
        assert!(g.detail.contains("2 affecting") && g.detail.contains("as of"));
        let (s, cur) = cache_load(d.path(), Task::Glsa, "k2").unwrap();
        assert!(!cur && s.provisional && s.detail.contains("refreshing"));
        let u = Fact { task: Task::Glsa, state: State::Unavailable, detail: "x".into(), count: None, elapsed_ms: 0, provisional: false };
        let d2 = tempfile::tempdir().unwrap();
        cache_store(d2.path(), &u, "k", 1);
        assert!(cache_load(d2.path(), Task::Glsa, "k").is_none());
        let disk = Fact { task: Task::DiskSpace, ..f.clone() };
        cache_store(d2.path(), &disk, "k", 1);
        assert!(cache_load(d2.path(), Task::DiskSpace, "k").is_none(), "only slow checks are cached");
    }
}
