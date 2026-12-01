//! Journal of every line port writes under /etc/portage (autounmask entries and recovery
//! `package.env` entries): append-only JSONL of events, folded into the current state.
//! It survives restarts; the marked blocks in /etc/portage stay the source of truth for what
//! Portage reads, the journal adds mode, creation time and build result.
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "config-changes.jsonl";

pub fn path_in(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE_NAME)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Stays until you revert it (the default).
    #[default]
    Persistent,
    /// Removed again after the run that needed it (with a warning when the package is installed).
    Temporary,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Persistent => "persistent",
            Mode::Temporary => "temporary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Event {
    pub ts: u64,
    pub id: u64,
    /// added | result | mode | removed
    pub event: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub entry: String,
    /// keyword | use | license | mask | env
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// For `result`: success | failed | cancelled | declined.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub result: String,
    /// For `removed`: why (revert, temporary, tidy).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// One entry that is (as far as the journal knows) still in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub file: PathBuf,
    pub entry: String,
    pub kind: String,
    pub cp: String,
    pub mode: Mode,
    pub created: u64,
    pub result: Option<String>,
}

pub fn read_events(path: &Path) -> Vec<Event> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| match serde_json::from_str::<Event>(l) {
            Ok(e) => Some(e),
            Err(e) => {
                eprintln!("port: skipping unreadable line in {}: {e}", path.display());
                None
            }
        })
        .collect()
}

/// Current entries, oldest first.
pub fn fold(events: &[Event]) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for e in events {
        match e.event.as_str() {
            "added" => out.push(Entry {
                id: e.id,
                file: PathBuf::from(&e.file),
                entry: e.entry.clone(),
                kind: e.kind.clone(),
                cp: e.cp.clone(),
                mode: e.mode.unwrap_or_default(),
                created: e.ts,
                result: None,
            }),
            "result" => {
                if let Some(x) = out.iter_mut().find(|x| x.id == e.id) {
                    x.result = Some(e.result.clone());
                }
            }
            "mode" => {
                if let (Some(x), Some(m)) = (out.iter_mut().find(|x| x.id == e.id), e.mode) {
                    x.mode = m;
                }
            }
            "removed" => out.retain(|x| x.id != e.id),
            _ => {}
        }
    }
    out
}

pub fn load(path: &Path) -> Vec<Entry> {
    fold(&read_events(path))
}

pub fn next_id(path: &Path) -> u64 {
    read_events(path).iter().map(|e| e.id).max().unwrap_or(0) + 1
}

/// Appends events, one `write_all` each (O_APPEND keeps small writes whole).
pub fn append(path: &Path, events: &[Event]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    for e in events {
        let mut line = serde_json::to_string(e).map_err(std::io::Error::other)?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
    }
    Ok(())
}

pub fn render(entries: &[Entry]) -> String {
    use crate::runner::logging::civil_from_epoch;
    let mut s = String::new();
    for e in entries {
        let (y, mo, d, h, mi, _) = civil_from_epoch(e.created);
        s.push_str(&format!(
            "  #{:<4} {:<10} {:<8} {:<40} {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}  build: {}\n      in {}\n",
            e.id,
            e.mode.name(),
            e.kind,
            e.entry,
            e.result.as_deref().unwrap_or("-"),
            e.file.display()
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(id: u64, entry: &str, mode: Mode) -> Event {
        Event { ts: 100 + id, id, event: "added".into(), file: "/etc/portage/x".into(), entry: entry.into(), kind: "keyword".into(), cp: "a/b".into(), mode: Some(mode), ..Default::default() }
    }

    #[test]
    fn fold_applies_results_modes_and_removals() {
        let ev = vec![
            added(1, "=a/b-1 ~amd64", Mode::Persistent),
            added(2, "=c/d-1 ~amd64", Mode::Temporary),
            Event { id: 1, event: "result".into(), result: "success".into(), ..Default::default() },
            Event { id: 2, event: "mode".into(), mode: Some(Mode::Persistent), ..Default::default() },
            added(3, "x/y foo", Mode::Persistent),
            Event { id: 3, event: "removed".into(), reason: "revert".into(), ..Default::default() },
        ];
        let st = fold(&ev);
        assert_eq!(st.len(), 2);
        assert_eq!(st[0].result.as_deref(), Some("success"));
        assert_eq!(st[1].mode, Mode::Persistent);
    }

    #[test]
    fn survives_restart() {
        let d = tempfile::tempdir().unwrap();
        let p = path_in(d.path());
        append(&p, &[added(1, "=a/b-1 ~amd64", Mode::Temporary)]).unwrap();
        assert_eq!(next_id(&p), 2);
        std::fs::OpenOptions::new().append(true).open(&p).unwrap().write_all(b"{truncated\n").unwrap();
        append(&p, &[Event { id: 1, event: "result".into(), result: "failed".into(), ..Default::default() }]).unwrap();
        let st = load(&p);
        assert_eq!(st.len(), 1);
        assert_eq!((st[0].mode, st[0].result.as_deref()), (Mode::Temporary, Some("failed")));
        assert!(render(&st).contains("#1"));
    }
}
