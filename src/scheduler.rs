//! One place that decides what may run at the same time (Phase 1.4). Three classes:
//! - `ReadOnly` (queries: eix, portageq, qlist, glsa-check, eselect news, vdb reads): run in
//!   parallel with each other and with writers;
//! - `Snapshot` (`emerge --pretend` and other emerge queries): read-only, but they read the whole state
//!   and Portage makes them wait for its own vdb lock during a merge (measured with
//!   contrib/stress-readonly.sh). They wait for any running writer here instead, so they never
//!   calculate against a half-synced repository or a half-merged vdb;
//! - `RepoWrite` (sync, eix-update, `emerge --regen`): one at a time, in the order submitted, so
//!   eix-update runs after the sync and never alongside it;
//! - `VdbWrite` (merge, unmerge, depclean): exclusive among writers. Whether read-only queries may run
//!   during a merge is `[scheduler] read_during_merge` (default true: Portage's readers take no lock;
//!   `contrib/stress-readonly.sh` checks this on a real system). When false, a merge waits for running
//!   queries and new queries wait for the merge.
//!
//! The locks are process-wide, so the workflow engine, the preflight checks and the `+` queue all
//! coordinate through them. Portage's own locks still guard against other processes.
use std::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    ReadOnly,
    Snapshot,
    RepoWrite,
    VdbWrite,
}

impl Class {
    pub fn name(self) -> &'static str {
        match self {
            Class::ReadOnly => "read-only",
            Class::Snapshot => "read-only (consistent snapshot)",
            Class::RepoWrite => "repository-writing",
            Class::VdbWrite => "vdb-writing",
        }
    }
}

/// Readers hold this shared; a vdb writer holds it exclusively only when reading during a merge is off.
static ALL: RwLock<()> = RwLock::new(());
/// Every writer (repository or vdb) holds this: writers never overlap.
static WRITER: Mutex<()> = Mutex::new(());
static READ_DURING_MERGE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_read_during_merge(on: bool) {
    READ_DURING_MERGE.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Held while a job of some class runs; dropping it releases the slot.
pub enum Guard {
    Read(Option<RwLockReadGuard<'static, ()>>),
    Write(std::sync::MutexGuard<'static, ()>, Option<RwLockWriteGuard<'static, ()>>, Option<RwLockReadGuard<'static, ()>>),
}

/// Blocks until a job of `class` may run.
pub fn acquire(class: Class) -> Guard {
    let strict = !READ_DURING_MERGE.load(std::sync::atomic::Ordering::SeqCst);
    match class {
        Class::ReadOnly => Guard::Read(strict.then(|| ALL.read().unwrap_or_else(|e| e.into_inner()))),
        // Holds the writer slot so no writer starts meanwhile (snapshots are rare and short-lived
        // compared with merges; two of them in one process simply run one after the other).
        Class::Snapshot => Guard::Write(WRITER.lock().unwrap_or_else(|e| e.into_inner()), None, strict.then(|| ALL.read().unwrap_or_else(|e| e.into_inner()))),
        Class::RepoWrite => {
            let w = WRITER.lock().unwrap_or_else(|e| e.into_inner());
            Guard::Write(w, None, strict.then(|| ALL.read().unwrap_or_else(|e| e.into_inner())))
        }
        Class::VdbWrite => {
            let w = WRITER.lock().unwrap_or_else(|e| e.into_inner());
            Guard::Write(w, strict.then(|| ALL.write().unwrap_or_else(|e| e.into_inner())), None)
        }
    }
}

/// The class of a command port runs.
pub fn classify(program: &str, args: &[String]) -> Class {
    let has = |a: &str| args.iter().any(|x| x == a);
    let short = |c: char| args.iter().any(|x| x.starts_with('-') && !x.starts_with("--") && x.contains(c));
    match program {
        "emaint" if args.iter().any(|a| a == "sync") => Class::RepoWrite,
        "eix-update" | "eix-sync" | "egencache" => Class::RepoWrite,
        "eselect" if args.first().map(String::as_str) == Some("repository") && args.iter().any(|a| matches!(a.as_str(), "enable" | "disable" | "remove" | "add")) => Class::RepoWrite,
        "emerge" => {
            if has("--info") || has("--version") || has("--help") {
                Class::ReadOnly
            } else if has("--pretend") || short('p') || has("--search") {
                Class::Snapshot
            } else if has("--sync") || has("--regen") || has("--metadata") {
                Class::RepoWrite
            } else {
                Class::VdbWrite
            }
        }
        "eclean" | "eclean-dist" | "eclean-pkg" | "revdep-rebuild" | "dispatch-conf" | "etc-update" | "eselect" if !args.iter().any(|a| a == "count" || a == "list" || a == "--pretend" || a == "-p") => {
            Class::VdbWrite
        }
        _ => Class::ReadOnly,
    }
}

pub struct Job<'a, T> {
    pub name: String,
    pub class: Class,
    pub run: Box<dyn FnOnce() -> T + Send + 'a>,
}

impl<'a, T> Job<'a, T> {
    pub fn new(name: impl Into<String>, class: Class, run: impl FnOnce() -> T + Send + 'a) -> Self {
        Job { name: name.into(), class, run: Box::new(run) }
    }
}

/// Runs `jobs` and returns their results in submission order. Read-only jobs start at once on their
/// own threads; writers run one at a time, in submission order, on one writer lane.
pub fn run_all<'a, T: Send + 'a>(jobs: Vec<Job<'a, T>>) -> Vec<T> {
    let n = jobs.len();
    let mut out: Vec<Option<T>> = (0..n).map(|_| None).collect();
    std::thread::scope(|sc| {
        let mut readers = Vec::new();
        let mut writes: Vec<(usize, Job<'a, T>)> = Vec::new();
        for (i, j) in jobs.into_iter().enumerate() {
            if j.class == Class::ReadOnly {
                readers.push((i, sc.spawn(move || {
                    let _g = acquire(Class::ReadOnly);
                    (j.run)()
                })));
            } else {
                writes.push((i, j));
            }
        }
        let lane = sc.spawn(move || {
            writes
                .into_iter()
                .map(|(i, j)| {
                    let _g = acquire(j.class);
                    (i, (j.run)())
                })
                .collect::<Vec<_>>()
        });
        for (i, h) in readers {
            if let Ok(v) = h.join() {
                out[i] = Some(v);
            }
        }
        if let Ok(v) = lane.join() {
            for (i, r) in v {
                out[i] = Some(r);
            }
        }
    });
    // Release builds abort on panic before this point; in debug/test builds a job's panic is the
    // caller's bug and is reported as such.
    out.into_iter().map(|o| o.expect("a scheduled job panicked (debug build)")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn classification() {
        assert_eq!(classify("emerge", &v(&["--pretend", "--verbose", "@world"])), Class::Snapshot);
        assert_eq!(classify("emerge", &v(&["-pv", "@world"])), Class::Snapshot);
        assert_eq!(classify("emerge", &v(&["--info"])), Class::ReadOnly);
        assert_eq!(classify("emerge", &v(&["--ask", "--verbose", "@world"])), Class::VdbWrite);
        assert_eq!(classify("emerge", &v(&["--ask", "--depclean"])), Class::VdbWrite);
        assert_eq!(classify("emerge", &v(&["--sync"])), Class::RepoWrite);
        assert_eq!(classify("emaint", &v(&["sync", "-a"])), Class::RepoWrite);
        assert_eq!(classify("emaint", &v(&["--check", "all"])), Class::ReadOnly);
        assert_eq!(classify("eix-update", &[]), Class::RepoWrite);
        assert_eq!(classify("eselect", &v(&["news", "count", "new"])), Class::ReadOnly);
        assert_eq!(classify("glsa-check", &v(&["--list", "affected"])), Class::ReadOnly);
        assert_eq!(classify("portageq", &v(&["envvar", "MAKEOPTS"])), Class::ReadOnly);
    }

    /// The test only: other tests in this binary must not hold the global locks meanwhile.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn readers_overlap_writers_never_do_and_repo_writes_keep_order() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let active_w = Arc::new(AtomicUsize::new(0));
        let max_w = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut jobs: Vec<Job<'_, ()>> = Vec::new();
        for i in 0..4 {
            jobs.push(Job::new(format!("query {i}"), Class::ReadOnly, || std::thread::sleep(Duration::from_millis(150))));
        }
        for (name, class) in [("sync", Class::RepoWrite), ("eix-update", Class::RepoWrite), ("merge", Class::VdbWrite)] {
            let (a, m, o) = (active_w.clone(), max_w.clone(), order.clone());
            jobs.push(Job::new(name, class, move || {
                let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                o.lock().unwrap().push(name);
                a.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        let t0 = Instant::now();
        let r = run_all(jobs);
        assert_eq!(r.len(), 7);
        assert!(t0.elapsed() < Duration::from_millis(450), "four 150 ms queries ran in parallel: {:?}", t0.elapsed());
        assert_eq!(max_w.load(Ordering::SeqCst), 1, "writers never overlap");
        assert_eq!(*order.lock().unwrap(), ["sync", "eix-update", "merge"]);
    }

    #[test]
    fn snapshots_never_overlap_writers() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let busy = Arc::new(AtomicUsize::new(0));
        let max = Arc::new(AtomicUsize::new(0));
        let mk = |name: &str, class| {
            let (b, m) = (busy.clone(), max.clone());
            Job::new(name, class, move || {
                let n = b.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(n, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(25));
                b.fetch_sub(1, Ordering::SeqCst);
            })
        };
        run_all(vec![mk("sync", Class::RepoWrite), mk("pretend", Class::Snapshot), mk("merge", Class::VdbWrite), mk("pretend 2", Class::Snapshot)]);
        assert_eq!(max.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn strict_mode_keeps_queries_out_of_a_merge() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        set_read_during_merge(false);
        let merging = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let overlap = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (m1, m2, ov) = (merging.clone(), merging.clone(), overlap.clone());
        let jobs = vec![
            Job::new("merge", Class::VdbWrite, move || {
                m1.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                m1.store(false, Ordering::SeqCst);
            }),
            Job::new("query", Class::ReadOnly, move || {
                if m2.load(Ordering::SeqCst) {
                    ov.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(20));
            }),
        ];
        run_all(jobs);
        set_read_during_merge(true);
        assert!(!overlap.load(Ordering::SeqCst));
    }
}
