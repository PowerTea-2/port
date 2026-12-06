//! Port's own journal of rebuilds (TOML, append-only), shown by `port history`.
//! Written once at start ("started") and once at the end; the final state is never
//! claimed before Portage has exited.
use crate::runner::logging::{civil_from_epoch, fmt_duration};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct OverrideRec {
    pub var: String,
    pub mode: String,
    pub value: String,
    /// Full value Portage was given (after appending), for verification.
    #[serde(default)]
    pub effective: String,
}

/// Flags Portage recorded in the vdb after the build (ebuilds may filter what was requested).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RecordedRec {
    pub var: String,
    /// The recorded value, or `unavailable` when the vdb has no such file.
    pub recorded: String,
    /// vdb file the value came from (empty when unavailable).
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Record {
    pub id: String,
    /// started | success | failed | cancelled | declined
    pub state: String,
    pub requested: String,
    pub installed_version: String,
    pub slot: String,
    pub atom: String,
    pub start: u64,
    pub end: u64,
    pub exit: i32,
    pub log: String,
    pub overrides: Vec<OverrideRec>,
    #[serde(default)]
    pub recorded: Vec<RecordedRec>,
}

/// Default rotation threshold for `history.jsonl`.
pub const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize, Default)]
struct LegacyFile {
    #[serde(default)]
    rebuild: Vec<Record>,
}

pub fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join("history.jsonl")
}

pub fn rotated(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

fn lock_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".lock");
    PathBuf::from(s)
}

/// Pre-JSONL journal (TOML); still read so earlier history stays visible, never written.
pub fn legacy_path_in(state_dir: &Path) -> PathBuf {
    state_dir.join("rebuilds.toml")
}

/// flock on a separate lock file. Appends hold it shared; scans and rotation hold it
/// exclusive (O_APPEND makes a small single write atomic, read-modify-rotate is not).
pub(crate) struct Lock(std::fs::File);

impl Lock {
    pub(crate) fn acquire(path: &Path, exclusive: bool) -> std::io::Result<Lock> {
        use std::os::unix::io::AsRawFd;
        let f = crate::runner::permissions::open_append(&lock_path(path))?;
        let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
        // SAFETY: the fd is valid for the lifetime of `f`; flock has no other preconditions.
        if unsafe { libc::flock(f.as_raw_fd(), op) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Lock(f))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: valid fd; closing the file would release the lock as well.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Appends one JSON line with a single `write_all`. Rotates first when the file is over `max_bytes`.
pub fn append(path: &Path, r: &Record) -> std::io::Result<()> {
    append_with_limit(path, r, DEFAULT_MAX_BYTES)
}

pub fn append_with_limit(path: &Path, r: &Record, max_bytes: u64) -> std::io::Result<()> {
    let mut line = serde_json::to_string(r).map_err(|e| std::io::Error::other(e.to_string()))?;
    line.push('\n');
    append_line_rotating(path, &line, max_bytes)
}

/// Appends `line` (one `write_all`, shared lock); first moves the file to `<path>.1` when it has
/// reached `max_bytes`. Shared by history.jsonl and actions.jsonl.
pub fn append_line_rotating(path: &Path, line: &str, max_bytes: u64) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= max_bytes) {
        rotate_if_needed(path, max_bytes)?;
    }
    let _l = Lock::acquire(path, false)?;
    let mut f = crate::runner::permissions::open_append(path)?;
    f.write_all(line.as_bytes())
}

/// Moves the current file to `<path>.1` (replacing an older rotation). Exclusive lock; the size
/// is re-checked under the lock so concurrent writers rotate only once.
fn rotate_if_needed(path: &Path, max_bytes: u64) -> std::io::Result<()> {
    let _l = Lock::acquire(path, true)?;
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= max_bytes) {
        std::fs::rename(path, rotated(path))?;
    }
    Ok(())
}

/// Parsed records of one file plus the number of unreadable lines that were skipped.
fn read_lines(path: &Path) -> (Vec<Record>, usize) {
    let Ok(bytes) = std::fs::read(path) else { return (Vec::new(), 0) };
    let text = String::from_utf8_lossy(&bytes);
    let (mut out, mut bad) = (Vec::new(), 0);
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Record>(l) {
            Ok(r) => out.push(r),
            Err(_) => bad += 1,
        }
    }
    (out, bad)
}

fn merge_into(all: &mut Vec<Record>, recs: Vec<Record>) {
    for r in recs {
        match all.iter_mut().find(|x| x.id == r.id) {
            Some(x) => {
                if r.end >= x.end {
                    *x = r
                }
            }
            None => all.push(r),
        }
    }
}

/// Loads the rotated file, the current file and (for the same directory) the legacy TOML journal.
/// Malformed or truncated lines are skipped with a warning, never fatal. Latest record per id wins.
pub fn load(path: &Path) -> Vec<Record> {
    let _l = Lock::acquire(path, false).ok();
    let mut all = Vec::new();
    let mut skipped = 0;
    for p in [rotated(path), path.to_path_buf()] {
        let (recs, bad) = read_lines(&p);
        skipped += bad;
        merge_into(&mut all, recs);
    }
    if let Some(dir) = path.parent() {
        if let Ok(t) = std::fs::read_to_string(legacy_path_in(dir)) {
            if let Ok(f) = toml::from_str::<LegacyFile>(&t) {
                let mut legacy = Vec::new();
                merge_into(&mut legacy, f.rebuild);
                legacy.extend(all);
                all = Vec::new();
                merge_into(&mut all, legacy);
            }
        }
    }
    if skipped > 0 {
        eprintln!("warning: skipped {skipped} unreadable line(s) in {}", path.display());
    }
    all
}

/// Loads and merges several journal files (primary first); latest record per id wins.
pub fn load_all(paths: &[PathBuf]) -> Vec<Record> {
    let mut all: Vec<Record> = Vec::new();
    for p in paths {
        merge_into(&mut all, load(p));
    }
    all.sort_by_key(|r| r.start);
    all
}

pub fn render(records: &[Record], limit: usize) -> String {
    let skip = records.len().saturating_sub(limit);
    let mut s = String::from("Rebuilds with temporary build flags (port journal)\n");
    if records.is_empty() {
        s.push_str("  (none)\n");
    }
    for r in &records[skip..] {
        let (y, mo, d, h, mi, _) = civil_from_epoch(r.start);
        let (state, dur) = match r.state.as_str() {
            "started" => ("INTERRUPTED".to_string(), "-".to_string()),
            st => (st.to_uppercase(), fmt_duration(r.end.saturating_sub(r.start))),
        };
        s.push_str(&format!(
            "  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}  {state:<11} {dur:>8}  exit {:<3} {}\n",
            r.exit, r.atom
        ));
        if r.requested != r.atom {
            s.push_str(&format!("      requested: {}  (installed {} slot {})\n", r.requested, r.installed_version, r.slot));
        }
        for o in &r.overrides {
            s.push_str(&format!("      {} [{}] {}\n", o.var, o.mode, o.value));
        }
        if r.overrides.is_empty() {
            s.push_str("      (no flag overrides)\n");
        }
        for rr in &r.recorded {
            s.push_str(&format!("      recorded {}: {}\n", rr.var, rr.recorded));
        }
        if !r.log.is_empty() {
            s.push_str(&format!("      log: {}\n", r.log));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: &str, exit: i32, end: u64) -> Record {
        Record {
            id: "100-1".into(),
            state: state.into(),
            requested: "mesa".into(),
            installed_version: "24.1.0".into(),
            slot: "0".into(),
            atom: "=media-libs/mesa-24.1.0:0::gentoo".into(),
            start: 100,
            end,
            exit,
            log: "/tmp/x.log".into(),
            overrides: vec![OverrideRec { var: "CFLAGS".into(), mode: "append".into(), value: "-flto \"q\"".into(), effective: String::new() }],
            recorded: vec![],
        }
    }

    #[test]
    fn merges_journals_from_several_dirs() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let mut r1 = rec("success", 0, 160);
        r1.id = "x".into();
        let mut r2 = rec("success", 0, 400);
        r2.id = "y".into();
        r2.start = 300;
        append(&path_in(a.path()), &r1).unwrap();
        append(&path_in(b.path()), &r2).unwrap();
        let all = load_all(&[path_in(a.path()), path_in(b.path()), path_in(&a.path().join("missing"))]);
        assert_eq!(all.len(), 2);
        assert!(all[0].start < all[1].start);
    }

    #[test]
    fn started_then_finished_merges() {
        let d = tempfile::tempdir().unwrap();
        let p = path_in(d.path());
        append(&p, &rec("started", 0, 0)).unwrap();
        assert_eq!(load(&p)[0].state, "started");
        assert!(render(&load(&p), 10).contains("INTERRUPTED"));
        append(&p, &rec("failed", 3, 160)).unwrap();
        let l = load(&p);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].exit, 3);
        let r = render(&l, 10);
        assert!(r.contains("FAILED") && r.contains("exit 3") && r.contains("CFLAGS [append] -flto \"q\"") && r.contains("00:01:00"));
    }
}
