//! Transaction history from Portage's own log (/var/log/emerge.log).
use crate::runner::logging::{civil_from_epoch, fmt_duration};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Completed,
    /// Started but never completed (failed, interrupted, or still running).
    Incomplete,
    Unmerged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub started: u64,
    pub package: String,
    pub duration: Option<u64>,
    pub status: Status,
}

fn split_line(line: &str) -> Option<(u64, &str)> {
    let (ts, rest) = line.split_once(':')?;
    Some((ts.trim().parse().ok()?, rest.trim_start()))
}

fn pkg_after_counter(rest: &str) -> Option<String> {
    // "(3 of 13) cat/pkg-1.0 to /"
    let after = rest.split_once(") ")?.1;
    Some(after.split_whitespace().next()?.to_string())
}

pub fn parse(log: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut open: Option<usize> = None;
    for line in log.lines() {
        let Some((ts, rest)) = split_line(line) else { continue };
        if let Some(r) = rest.strip_prefix(">>> emerge ") {
            if let Some(pkg) = pkg_after_counter(r) {
                entries.push(Entry { started: ts, package: pkg, duration: None, status: Status::Incomplete });
                open = Some(entries.len() - 1);
            }
        } else if let Some(r) = rest.strip_prefix("::: completed emerge ") {
            if let Some(pkg) = pkg_after_counter(r) {
                if let Some(e) = entries.iter_mut().rev().find(|e| e.package == pkg && e.status == Status::Incomplete) {
                    e.duration = Some(ts.saturating_sub(e.started));
                    e.status = Status::Completed;
                }
                open = None;
            }
        } else if let Some(pkg) = rest.strip_prefix(">>> unmerge success: ") {
            entries.push(Entry { started: ts, package: pkg.trim().to_string(), duration: None, status: Status::Unmerged });
        }
    }
    let _ = open;
    entries
}

pub fn render(entries: &[Entry], limit: usize) -> String {
    let skip = entries.len().saturating_sub(limit);
    let mut out = String::from("  date (UTC)        status      duration  package\n");
    for e in &entries[skip..] {
        let (y, mo, d, h, mi, _) = civil_from_epoch(e.started);
        let (st, dur) = match e.status {
            Status::Completed => ("merged    ", e.duration.map(fmt_duration).unwrap_or_default()),
            Status::Incomplete => ("INCOMPLETE", "-".into()),
            Status::Unmerged => ("unmerged  ", "-".into()),
        };
        out.push_str(&format!("  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}  {st}  {dur:>8}  {}\n", e.package));
    }
    if entries.is_empty() {
        out.push_str("  (no transactions recorded)\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
1700000000: Started emerge on: Nov 14, 2023 22:13:20
1700000010:  >>> emerge (1 of 2) dev-libs/foo-1.0 to /
1700000100:  === (1 of 2) Cleaning (dev-libs/foo-1.0::/x.ebuild)
1700000110:  ::: completed emerge (1 of 2) dev-libs/foo-1.0 to /
1700000120:  >>> emerge (2 of 2) dev-libs/bar-2.0 to /
1700000200:  *** terminating.
1700000300:  >>> unmerge success: app-misc/old-1.2
";

    #[test]
    fn pairs_and_flags_incomplete() {
        let e = parse(LOG);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].duration, Some(100));
        assert_eq!(e[0].status, Status::Completed);
        assert_eq!(e[1].status, Status::Incomplete);
        assert_eq!(e[2].status, Status::Unmerged);
        let r = render(&e, 10);
        assert!(r.contains("INCOMPLETE"));
        assert!(r.contains("00:01:40"));
    }
}
