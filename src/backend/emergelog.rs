//! Incremental `emerge.log` reading. The log only grows (until logrotate replaces it), so readers
//! remember a byte offset and parse only what was appended. Build durations are kept in a small
//! cache file in the state dir; a rotated or truncated log (new inode, or shorter than the offset)
//! is read again from the start.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Complete lines appended after `offset`, and the offset just past them. A partial last line
/// (Portage still writing) is left for the next read. A log shorter than `offset` is read from 0.
pub fn read_since(path: &Path, offset: u64) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let start = if offset > len { 0 } else { offset };
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf)?;
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(end);
    Ok((String::from_utf8_lossy(&buf).into_owned(), start + end as u64))
}

fn inode(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map_or(0, |m| m.ino())
}

/// Build durations per package name (`cat/pn`, version stripped), in seconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Durations {
    pub inode: u64,
    pub offset: u64,
    /// Merges started but not yet completed at `offset`: cpv -> start time.
    pub open: BTreeMap<String, u64>,
    pub by_name: BTreeMap<String, Vec<u64>>,
}

impl Durations {
    /// Feeds complete log lines (`<epoch>:  >>> emerge (1 of 3) cat/pkg-1 to /` and
    /// `<epoch>:  ::: completed emerge (1 of 3) cat/pkg-1 to /`).
    pub fn feed(&mut self, text: &str) {
        for l in text.lines() {
            let Some((ts, rest)) = l.split_once(':') else { continue };
            let Ok(ts) = ts.trim().parse::<u64>() else { continue };
            let rest = rest.trim_start();
            let pkg_of = |r: &str| r.split_once(") ").and_then(|(_, p)| p.split_whitespace().next()).map(String::from);
            if let Some(p) = rest.strip_prefix(">>> emerge (").and_then(pkg_of) {
                self.open.insert(p, ts);
            } else if let Some(p) = rest.strip_prefix("::: completed emerge (").and_then(pkg_of) {
                if let Some(start) = self.open.remove(&p) {
                    let name = p.split_once('/').and_then(|(c, pf)| crate::backend::vdb::split_pf(pf).map(|(n, _)| format!("{c}/{n}"))).unwrap_or(p);
                    self.by_name.entry(name).or_default().push(ts.saturating_sub(start));
                }
            }
        }
    }

    /// Brings the index up to date with `log`, reading only what was appended since last time.
    pub fn update(&mut self, log: &Path) -> std::io::Result<()> {
        let ino = inode(log);
        let len = std::fs::metadata(log)?.len();
        if ino != self.inode || len < self.offset {
            *self = Durations { inode: ino, ..Default::default() };
        }
        let (text, end) = read_since(log, self.offset)?;
        self.feed(&text);
        self.offset = end;
        Ok(())
    }
}

pub const CACHE_FILE: &str = "emerge-log-durations.json";

/// Durations from `log`, using (and refreshing) the cache in `state_dir` when it is writable.
/// The first call reads the whole log; later calls read only what was appended.
pub fn durations(log: &Path, state_dir: &Path) -> BTreeMap<String, Vec<u64>> {
    let cache = state_dir.join(CACHE_FILE);
    let mut d: Durations = std::fs::read_to_string(&cache).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let before = d.offset;
    if d.update(log).is_err() {
        return BTreeMap::new();
    }
    if d.offset != before {
        if let Ok(text) = serde_json::to_string(&d) {
            let _ = std::fs::create_dir_all(state_dir);
            let tmp = cache.with_extension("tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &cache);
            }
        }
    }
    d.by_name
}

/// Last `=== Sync completed for <repo>` time per repository, from the final 2 MiB of the log
/// (Portage writes one line per repository and sync).
pub fn last_syncs(log: &Path) -> BTreeMap<String, u64> {
    let len = std::fs::metadata(log).map_or(0, |m| m.len());
    let (text, _) = read_since(log, len.saturating_sub(2 << 20)).unwrap_or_default();
    let mut out = BTreeMap::new();
    for l in text.lines() {
        let Some((ts, rest)) = l.split_once(':') else { continue };
        let (Ok(ts), Some(repo)) = (ts.trim().parse::<u64>(), rest.trim().strip_prefix("=== Sync completed for ")) else { continue };
        out.insert(repo.trim().to_string(), ts);
    }
    out
}

/// Seconds since the least recently synced repository was synced; None when any synced
/// repository has no record (never synced through Portage, or the log is unreadable).
/// `repos`: names of the repositories that sync (local ones have nothing to sync).
pub fn sync_age(log: &Path, repos: &[String], now: u64) -> Option<u64> {
    let last = last_syncs(log);
    let oldest = repos.iter().map(|r| last.get(r).copied()).collect::<Option<Vec<u64>>>()?.into_iter().min()?;
    Some(now.saturating_sub(oldest))
}

/// "3 h ago", "2 days ago", ...
pub fn age_words(secs: u64) -> String {
    match secs {
        s if s < 3600 => format!("{} min ago", (s / 60).max(1)),
        s if s < 2 * 86400 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_age_is_the_oldest_repository() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("emerge.log");
        std::fs::write(&log, "1000:  *** emerge --sync\n1100: === Sync completed for gentoo\n1200: === Sync completed for guru\n5000: === Sync completed for gentoo\ngarbage\n").unwrap();
        assert_eq!(last_syncs(&log).get("gentoo"), Some(&5000));
        let r = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(sync_age(&log, &r(&["gentoo", "guru"]), 9000), Some(7800), "guru is the oldest");
        assert_eq!(sync_age(&log, &r(&["gentoo"]), 9000), Some(4000));
        assert_eq!(sync_age(&log, &r(&["gentoo", "steam-overlay"]), 9000), None, "a repository never synced");
        assert_eq!(sync_age(&d.path().join("none"), &r(&["gentoo"]), 9000), None);
        assert_eq!(sync_age(&log, &[], 9000), None);
        assert_eq!((age_words(30), age_words(3 * 3600), age_words(5 * 86400)), ("1 min ago".into(), "3 h ago".into(), "5 days ago".into()));
    }
    use std::io::Write;

    #[test]
    fn reads_only_appended_complete_lines_and_handles_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("emerge.log");
        std::fs::write(&log, "100:  >>> emerge (1 of 1) a/b-1 to /\n150:  ::: completed emerge (1 of 1) a/b-1 to /\n200:  >>> emer").unwrap();
        let (t, off) = read_since(&log, 0).unwrap();
        assert_eq!(t.lines().count(), 2, "partial line left for later");
        std::fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(b"ge (1 of 1) a/b-2 to /\n290:  ::: completed emerge (1 of 1) a/b-2 to /\n").unwrap();
        let (t2, off2) = read_since(&log, off).unwrap();
        assert!(t2.starts_with("200:  >>> emerge (1 of 1) a/b-2"));
        assert!(off2 > off);

        let state = dir.path().join("state");
        assert_eq!(durations(&log, &state)["a/b"], [50, 90]);
        // cached: a second call reads nothing new and gives the same answer
        let cached: Durations = serde_json::from_str(&std::fs::read_to_string(state.join(CACHE_FILE)).unwrap()).unwrap();
        assert_eq!(cached.offset, std::fs::metadata(&log).unwrap().len());
        assert_eq!(durations(&log, &state)["a/b"], [50, 90]);
        // appended merge is picked up incrementally
        std::fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(b"300:  >>> emerge (1 of 1) c/d-1 to /\n310:  ::: completed emerge (1 of 1) c/d-1 to /\n").unwrap();
        let d = durations(&log, &state);
        assert_eq!((d["a/b"].len(), d["c/d"].clone()), (2, vec![10]));
        // rotation: a new, shorter log starts over
        std::fs::remove_file(&log).unwrap();
        std::fs::write(&log, "5:  >>> emerge (1 of 1) e/f-1 to /\n9:  ::: completed emerge (1 of 1) e/f-1 to /\n").unwrap();
        let d = durations(&log, &state);
        assert_eq!(d.keys().collect::<Vec<_>>(), ["e/f"]);
    }

    #[test]
    fn matches_the_full_parse() {
        let log = "1:  >>> emerge (1 of 2) a/b-1 to /\n4:  ::: completed emerge (1 of 2) a/b-1 to /\n5:  >>> emerge (2 of 2) x/y-2.0-r1 to /\n15:  ::: completed emerge (2 of 2) x/y-2.0-r1 to /\n";
        let mut d = Durations::default();
        d.feed(log);
        assert_eq!(d.by_name, crate::extras::durations_by_name(log));
    }
}
