//! Journal of the maintenance commands port runs (`resume`, `fetch`, `overlay`, `use`, ...):
//! append-only JSONL in the state dir, shown by `port history`. Portage's own record stays
//! `emerge.log`; this says which port command started what, with which result.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "actions.jsonl";

pub fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Action {
    pub ts: u64,
    /// e.g. "resume", "fetch", "overlay enable"
    pub command: String,
    /// What it acted on, in plain words (atoms, repository, flags).
    pub detail: String,
    /// Exit status of what ran (0 = success); 4 = declined/cancelled.
    pub exit: i32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

/// Rotates to `actions.jsonl.1` at this size (about 10,000 actions); both files are read.
pub const MAX_BYTES: u64 = 1 << 20;

pub fn append(path: &Path, a: &Action) -> std::io::Result<()> {
    let mut line = serde_json::to_string(a).map_err(std::io::Error::other)?;
    line.push('\n');
    crate::workflow::journal::append_line_rotating(path, &line, MAX_BYTES)
}

/// The rotated file, then the current one (oldest first).
pub fn load(path: &Path) -> Vec<Action> {
    [crate::workflow::journal::rotated(path), path.to_path_buf()]
        .iter()
        .flat_map(|p| std::fs::read_to_string(p).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect::<Vec<Action>>())
        .collect()
}

pub fn render(actions: &[Action], limit: usize) -> String {
    use crate::runner::logging::civil_from_epoch;
    let mut s = String::from("port actions:\n");
    for a in &actions[actions.len().saturating_sub(limit)..] {
        let (y, mo, d, h, mi, _) = civil_from_epoch(a.ts);
        let result = match (a.dry_run, a.exit) {
            (true, _) => "dry run".to_string(),
            (_, 0) => "ok".into(),
            (_, 4) => "declined".into(),
            (_, c) => format!("exit {c}"),
        };
        s.push_str(&format!("  {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}  {:<16} {:<9} {}\n", a.command, result, a.detail));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_render() {
        let d = tempfile::tempdir().unwrap();
        let p = path_in(d.path());
        append(&p, &Action { ts: 0, command: "overlay enable".into(), detail: "guru".into(), exit: 0, dry_run: false }).unwrap();
        append(&p, &Action { ts: 60, command: "resume".into(), detail: "--skipfirst".into(), exit: 4, dry_run: false }).unwrap();
        append(&p, &Action { ts: 120, command: "fetch".into(), detail: "@world".into(), exit: 0, dry_run: true }).unwrap();
        let all = load(&p);
        assert_eq!(all.len(), 3);
        let r = render(&all, 2);
        assert!(!r.contains("guru") && r.contains("declined") && r.contains("dry run"));
    }

    #[test]
    fn rotates_at_the_limit_and_still_reads_both_files() {
        let d = tempfile::tempdir().unwrap();
        let p = path_in(d.path());
        let a = |ts: u64| Action { ts, command: "fetch".into(), detail: "@world".into(), exit: 0, dry_run: false };
        let line = format!("{}\n", serde_json::to_string(&a(1)).unwrap());
        std::fs::write(&p, line.repeat((MAX_BYTES as usize / line.len()) + 1)).unwrap();
        let before = load(&p).len();
        append(&p, &a(2)).unwrap();
        assert!(crate::workflow::journal::rotated(&p).exists());
        assert!(std::fs::metadata(&p).unwrap().len() < 200, "fresh file");
        let all = load(&p);
        assert_eq!(all.len(), before + 1);
        assert_eq!(all.last().unwrap().ts, 2, "newest last");
    }
}
