//! Explicit, reviewable handling of Portage's autounmask suggestions.
//! Portage computes the changes; `port` parses them, shows them, and only after
//! confirmation appends them in a clearly marked block that can be reverted.
use crate::runner::logging::civil_from_epoch;
use std::path::{Path, PathBuf};

pub const BEGIN: &str = "# >>> port autounmask";
pub const END: &str = "# <<< port autounmask";
const FILE_NAME: &str = "port-autounmask";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Keyword,
    Use,
    License,
    Mask,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Keyword, Kind::Use, Kind::License, Kind::Mask];
    pub fn file(self) -> &'static str {
        match self {
            Kind::Keyword => "package.accept_keywords",
            Kind::Use => "package.use",
            Kind::License => "package.license",
            Kind::Mask => "package.unmask",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: Kind,
    pub comments: Vec<String>,
    pub entry: String,
}

fn header_kind(l: &str) -> Option<Kind> {
    let r = l.trim().strip_prefix("The following ")?;
    let (k, rest) = r.split_once(" changes")?;
    if !rest.contains("necessary") {
        return None;
    }
    match k.to_lowercase().as_str() {
        "keyword" => Some(Kind::Keyword),
        "use" => Some(Kind::Use),
        "license" => Some(Kind::License),
        "mask" => Some(Kind::Mask),
        _ => None,
    }
}

fn looks_like_entry(l: &str) -> bool {
    if l.starts_with('#') {
        return false;
    }
    let t = l.trim_start_matches(|c: char| "=<>~!".contains(c));
    t.split_whitespace().next().map_or(false, |tok| tok.contains('/'))
}

/// Parses `emerge --pretend` output (ANSI already stripped).
pub fn parse(lines: &[String]) -> Vec<Change> {
    let mut out = Vec::new();
    let mut section: Option<Kind> = None;
    let mut comments: Vec<String> = Vec::new();
    for raw in lines {
        let l = raw.trim_end();
        if let Some(k) = header_kind(l) {
            section = Some(k);
            comments.clear();
            continue;
        }
        let Some(kind) = section else { continue };
        let t = l.trim();
        if t.is_empty() || t.starts_with("(see ") {
            continue;
        }
        if t.starts_with('#') {
            comments.push(t.to_string());
        } else if looks_like_entry(t) {
            out.push(Change { kind, comments: std::mem::take(&mut comments), entry: t.to_string() });
        } else {
            section = None;
            comments.clear();
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Planned {
    pub path: PathBuf,
    pub lines: Vec<String>,
}

pub fn target(portage_dir: &Path, kind: Kind) -> PathBuf {
    let p = portage_dir.join(kind.file());
    if p.is_file() {
        p
    } else {
        p.join(FILE_NAME)
    }
}

/// What would be appended, minus entries already present in the target file.
pub fn plan(portage_dir: &Path, changes: &[Change]) -> Vec<Planned> {
    let mut plans = Vec::new();
    for kind in Kind::ALL {
        let path = target(portage_dir, kind);
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<String> = Vec::new();
        for c in changes.iter().filter(|c| c.kind == kind) {
            if existing.lines().any(|l| l.trim() == c.entry) || lines.contains(&c.entry) {
                continue;
            }
            lines.extend(c.comments.iter().cloned());
            lines.push(c.entry.clone());
        }
        if !lines.is_empty() {
            plans.push(Planned { path, lines });
        }
    }
    plans
}

pub fn apply(plans: &[Planned], now_secs: u64) -> std::io::Result<()> {
    use std::io::Write;
    let (y, mo, d, h, mi, _) = civil_from_epoch(now_secs);
    for p in plans {
        if let Some(parent) = p.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p.path)?;
        writeln!(f, "\n{BEGIN} {y:04}-{mo:02}-{d:02} {h:02}:{mi:02} UTC")?;
        for l in &p.lines {
            writeln!(f, "{l}")?;
        }
        writeln!(f, "{END}")?;
    }
    Ok(())
}

fn strip_blocks(text: &str) -> (String, usize) {
    let mut out = Vec::new();
    let mut inside = false;
    let mut removed = 0;
    for l in text.lines() {
        if l.starts_with(BEGIN) {
            inside = true;
            removed += 1;
            continue;
        }
        if inside {
            if l.starts_with(END) {
                inside = false;
            }
            continue;
        }
        out.push(l);
    }
    while out.last().map_or(false, |l| l.trim().is_empty()) {
        out.pop();
    }
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    (s, removed)
}

fn candidate_files(portage_dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for k in Kind::ALL {
        let p = portage_dir.join(k.file());
        if p.is_file() {
            v.push(p);
        } else if let Ok(rd) = std::fs::read_dir(&p) {
            v.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_file()));
        }
    }
    v
}

/// Files containing port-made blocks, with the block count (read-only).
pub fn find_blocks(portage_dir: &Path) -> Vec<(PathBuf, usize)> {
    candidate_files(portage_dir)
        .into_iter()
        .filter_map(|p| {
            let t = std::fs::read_to_string(&p).ok()?;
            let (_, n) = strip_blocks(&t);
            (n > 0).then_some((p, n))
        })
        .collect()
}

/// Removes every port-made block; removes files that become empty and were created by port.
pub fn revert(portage_dir: &Path) -> std::io::Result<Vec<(PathBuf, usize)>> {
    let found = find_blocks(portage_dir);
    for (p, _) in &found {
        let (s, _) = strip_blocks(&std::fs::read_to_string(p)?);
        if s.trim().is_empty() && p.file_name().map_or(false, |n| n == FILE_NAME) {
            std::fs::remove_file(p)?;
        } else {
            std::fs::write(p, s)?;
        }
    }
    Ok(found)
}

pub fn preview_args(atoms: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["--pretend", "--verbose", "--autounmask=y", "--autounmask-write=n"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.extend(atoms.iter().cloned());
    a
}

pub fn render(plans: &[Planned]) -> String {
    let mut s = String::new();
    for p in plans {
        s.push_str(&format!("  append to {}:\n", p.path.display()));
        for l in &p.lines {
            s.push_str(&format!("    {l}\n"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    const OUT: &str = r#"
Calculating dependencies... done!

The following keyword changes are necessary to proceed:
 (see "package.accept_keywords" in the portage(5) man page for more details)
# required by app-editors/micro (argument)
=app-editors/micro-2.0.15 ~amd64

The following USE changes are necessary to proceed:
 (see "package.use" in the portage(5) man page for more details)
# required by www-client/foo-1 (argument)
>=dev-libs/bar-2 baz -qux

The following mask changes are necessary to proceed:
 (see "package.unmask" in the portage(5) man page for more details)
# required by x/y (argument)
# /var/db/repos/gentoo/profiles/package.mask:
# masked for testing
=x/y-1

Use --autounmask-write to write changes to config files (honoring
CONFIG_PROTECT). Carefully examine the list of proposed changes,
"#;

    #[test]
    fn parses_sections() {
        let c = parse(&lines(OUT));
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].kind, Kind::Keyword);
        assert_eq!(c[0].entry, "=app-editors/micro-2.0.15 ~amd64");
        assert_eq!(c[0].comments, ["# required by app-editors/micro (argument)"]);
        assert_eq!(c[1].kind, Kind::Use);
        assert_eq!(c[1].entry, ">=dev-libs/bar-2 baz -qux");
        assert_eq!(c[2].kind, Kind::Mask);
        assert_eq!(c[2].comments.len(), 3);
    }

    #[test]
    fn plain_failure_has_no_changes() {
        assert!(parse(&lines("!!! All ebuilds that could satisfy \"a/b\" have been masked.\n")).is_empty());
    }

    #[test]
    fn apply_dir_file_and_missing() {
        let d = tempfile::tempdir().unwrap();
        let pd = d.path();
        std::fs::create_dir_all(pd.join("package.accept_keywords")).unwrap();
        std::fs::write(pd.join("package.use"), "existing/pkg foo\n").unwrap();
        let ch = parse(&lines(OUT));
        let pl = plan(pd, &ch);
        assert_eq!(pl.len(), 3);
        assert_eq!(pl[0].path, pd.join("package.accept_keywords/port-autounmask"));
        assert_eq!(pl[1].path, pd.join("package.use"));
        assert_eq!(pl[2].path, pd.join("package.unmask/port-autounmask"));
        apply(&pl, 1_700_000_000).unwrap();
        let kw = std::fs::read_to_string(pd.join("package.accept_keywords/port-autounmask")).unwrap();
        assert!(kw.contains("=app-editors/micro-2.0.15 ~amd64"));
        assert!(kw.contains("2023-11-14 22:13 UTC"));
        let u = std::fs::read_to_string(pd.join("package.use")).unwrap();
        assert!(u.starts_with("existing/pkg foo\n"));
        // idempotent
        assert!(plan(pd, &ch).is_empty());
    }

    #[test]
    fn revert_restores() {
        let d = tempfile::tempdir().unwrap();
        let pd = d.path();
        std::fs::write(pd.join("package.use"), "existing/pkg foo\n").unwrap();
        let ch = parse(&lines(OUT));
        apply(&plan(pd, &ch), 0).unwrap();
        assert_eq!(find_blocks(pd).len(), 3);
        revert(pd).unwrap();
        assert_eq!(std::fs::read_to_string(pd.join("package.use")).unwrap(), "existing/pkg foo\n");
        assert!(!pd.join("package.accept_keywords/port-autounmask").exists());
        assert!(find_blocks(pd).is_empty());
    }
}
