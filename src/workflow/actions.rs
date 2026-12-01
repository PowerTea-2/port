//! Journal of the maintenance commands port runs (`resume`, `fetch`, `overlay`, `use`, ...):
//! append-only JSONL in the state dir, shown by `port history`. Portage's own record stays
//! `emerge.log`; this says which port command started what, with which result.
use serde::{Deserialize, Serialize};
use std::io::Write;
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

pub fn append(path: &Path, a: &Action) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut line = serde_json::to_string(a).map_err(std::io::Error::other)?;
    line.push('\n');
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(line.as_bytes())
}

pub fn load(path: &Path) -> Vec<Action> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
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
}
