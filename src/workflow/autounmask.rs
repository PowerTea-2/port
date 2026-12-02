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
    /// `package.env` entry pointing at an env file port created (failed-build recovery).
    Env,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Keyword, Kind::Use, Kind::License, Kind::Mask, Kind::Env];
    pub fn file(self) -> &'static str {
        match self {
            Kind::Keyword => "package.accept_keywords",
            Kind::Use => "package.use",
            Kind::License => "package.license",
            Kind::Mask => "package.unmask",
            Kind::Env => "package.env",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Kind::Keyword => "keyword",
            Kind::Use => "use",
            Kind::License => "license",
            Kind::Mask => "mask",
            Kind::Env => "env",
        }
    }
    pub fn of_path(portage_dir: &Path, p: &Path) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| p.starts_with(portage_dir.join(k.file())))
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
    /// Changes in this plan that deserve extra attention (`cat/pkg: why`).
    pub warnings: Vec<String>,
}

/// How a keyword change is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeywordScope {
    /// Exactly what Portage proposes (`=cat/pkg-1.2 ~amd64`): only that version.
    #[default]
    Version,
    /// `cat/pkg ~amd64`: follow the testing branch of that package, so the next version bump does
    /// not need another change. Never applied to `**` (live/unkeyworded) entries.
    Package,
}

// ---------------------------------------------------------------------------------------------
// Atoms

/// The parts of a Portage atom that matter for config entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atom {
    /// `=`, `>=`, `<=`, `<`, `>`, `~` or empty.
    pub op: String,
    /// `category/name`
    pub cp: String,
    /// Version without operator (may end in `*` for `=cat/pkg-1*`).
    pub version: Option<String>,
}

/// True when `v` is a Gentoo version string (`1.2.3a_rc1_p2-r3`, optionally ending in `*`).
pub fn is_version(v: &str) -> bool {
    let v = v.strip_suffix('*').unwrap_or(v);
    let main = match v.rsplit_once("-r") {
        Some((m, r)) if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()) => m,
        _ => v,
    };
    let mut parts = main.split('_');
    let Some(nums) = parts.next() else { return false };
    let nums = nums.strip_suffix(|c: char| c.is_ascii_lowercase()).unwrap_or(nums);
    if nums.is_empty() || !nums.split('.').all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    parts.all(|suf| {
        ["alpha", "beta", "pre", "rc", "p"].iter().any(|k| suf.strip_prefix(k).map_or(false, |n| n.chars().all(|c| c.is_ascii_digit())))
    })
}

/// Splits `name-1.2-r1` into (`name`, `1.2-r1`); `None` when there is no version.
pub fn split_pv(pv: &str) -> Option<(&str, &str)> {
    pv.match_indices('-').find_map(|(i, _)| {
        let (n, v) = (&pv[..i], &pv[i + 1..]);
        (!n.is_empty() && v.starts_with(|c: char| c.is_ascii_digit()) && is_version(v)).then_some((n, v))
    })
}

/// Parses the atom at the start of a config entry (`>=cat/pkg-1.2:3::repo[use]`).
pub fn parse_atom(atom: &str) -> Option<Atom> {
    let op_len = atom.find(|c: char| !"=<>~!".contains(c)).unwrap_or(atom.len());
    let (op, rest) = atom.split_at(op_len);
    let rest = rest.split(|c| c == ':' || c == '[').next().unwrap_or(rest);
    let (cat, pv) = rest.split_once('/')?;
    if cat.is_empty() || pv.is_empty() || op.contains('!') {
        return None;
    }
    if op.is_empty() {
        return Some(Atom { op: String::new(), cp: rest.to_string(), version: None });
    }
    let (name, ver) = split_pv(pv)?;
    Some(Atom { op: op.to_string(), cp: format!("{cat}/{name}"), version: Some(ver.to_string()) })
}

fn split_entry(entry: &str) -> (&str, Vec<&str>) {
    let mut it = entry.split_whitespace();
    let atom = it.next().unwrap_or("");
    (atom, it.collect())
}

impl Change {
    pub fn atom(&self) -> Option<Atom> {
        parse_atom(split_entry(&self.entry).0)
    }

    /// The entry as it will be written under `scope`.
    pub fn scoped_entry(&self, scope: KeywordScope) -> String {
        if self.kind != Kind::Keyword || scope == KeywordScope::Version {
            return self.entry.clone();
        }
        let (atom, toks) = split_entry(&self.entry);
        let only_testing = !toks.is_empty() && toks.iter().all(|t| t.starts_with('~'));
        match parse_atom(atom) {
            Some(a) if a.op == "=" && only_testing && !a.version.as_deref().unwrap_or("").ends_with('*') => format!("{} {}", a.cp, toks.join(" ")),
            _ => self.entry.clone(),
        }
    }

    /// Why this change deserves extra attention, if it does.
    pub fn warning(&self) -> Option<String> {
        let (_, toks) = split_entry(&self.entry);
        match self.kind {
            Kind::Mask => {
                let reason: Vec<&str> = self
                    .comments
                    .iter()
                    .map(|c| c.trim_start_matches('#').trim())
                    .filter(|c| !c.is_empty() && !c.starts_with("required by") && !c.starts_with('/'))
                    .collect();
                Some(if reason.is_empty() {
                    "masked by the Gentoo developers (package.mask): known problems are likely".to_string()
                } else {
                    format!("masked by the Gentoo developers: {}", reason.join(" "))
                })
            }
            Kind::Keyword if toks.iter().any(|t| *t == "**") => {
                Some("has no keywords at all (live/VCS or untested ebuild): it may not build or may change daily".into())
            }
            Kind::License => Some(format!("needs you to accept license(s): {}", toks.join(" "))),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Existing configuration

/// Every file Portage reads for `kind` (a file, or a directory read recursively), sorted.
pub fn config_files(portage_dir: &Path, kind: Kind) -> Vec<PathBuf> {
    fn walk(p: &Path, out: &mut Vec<PathBuf>) {
        if p.is_file() {
            out.push(p.to_path_buf());
        } else if let Ok(rd) = std::fs::read_dir(p) {
            let mut v: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().map_or(false, |n| { let n = n.to_string_lossy(); !n.starts_with('.') && !n.ends_with('~') }))
                .collect();
            v.sort();
            for c in v {
                walk(&c, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(&portage_dir.join(kind.file()), &mut out);
    out
}

/// Non-comment entries in effect for `kind`.
pub fn existing_entries(portage_dir: &Path, kind: Kind) -> Vec<String> {
    config_files(portage_dir, kind)
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .flat_map(|t| t.lines().map(|l| l.split('#').next().unwrap_or("").trim().to_string()).collect::<Vec<_>>())
        .filter(|l| !l.is_empty())
        .collect()
}

/// True when `have` already grants everything `want` asks for: same tokens (or more), and the
/// same atom, or an unversioned atom for the same package.
pub fn covers(have: &str, want: &str) -> bool {
    let (ha, ht) = split_entry(have);
    let (wa, wt) = split_entry(want);
    if !wt.iter().all(|t| ht.contains(t)) {
        return false;
    }
    if ha == wa {
        return true;
    }
    match (parse_atom(ha), parse_atom(wa)) {
        (Some(h), Some(w)) => h.op.is_empty() && h.cp == w.cp,
        _ => false,
    }
}

pub fn target(portage_dir: &Path, kind: Kind) -> PathBuf {
    let p = portage_dir.join(kind.file());
    if p.is_file() {
        p
    } else {
        p.join(FILE_NAME)
    }
}

/// What would be appended, minus entries already granted anywhere in Portage's config.
pub fn plan(portage_dir: &Path, changes: &[Change]) -> Vec<Planned> {
    plan_scoped(portage_dir, changes, KeywordScope::Version)
}

pub fn plan_scoped(portage_dir: &Path, changes: &[Change], scope: KeywordScope) -> Vec<Planned> {
    let mut plans = Vec::new();
    for kind in Kind::ALL {
        let path = target(portage_dir, kind);
        let existing = existing_entries(portage_dir, kind);
        let mut added: Vec<String> = Vec::new();
        let mut lines: Vec<String> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        for c in changes.iter().filter(|c| c.kind == kind) {
            let entry = c.scoped_entry(scope);
            if existing.iter().chain(added.iter()).any(|h| covers(h, &entry) || covers(h, &c.entry)) {
                continue;
            }
            lines.extend(c.comments.iter().cloned());
            if let Some(w) = c.warning() {
                lines.push(format!("# port: {w}"));
                warnings.push(format!("{}: {w}", c.atom().map(|a| a.cp).unwrap_or_else(|| c.entry.clone())));
            }
            lines.push(entry.clone());
            added.push(entry);
        }
        if !lines.is_empty() {
            plans.push(Planned { path, lines, warnings });
        }
    }
    plans
}

/// When every change is a `~arch` keyword change: the keywords for a one-shot
/// `ACCEPT_KEYWORDS` in emerge's environment (incremental; applies to the whole transaction).
pub fn one_shot_keywords(changes: &[Change]) -> Option<String> {
    let mut kw: Vec<&str> = Vec::new();
    for c in changes {
        let toks = split_entry(&c.entry).1;
        if c.kind != Kind::Keyword || toks.is_empty() || !toks.iter().all(|t| t.starts_with('~') && t.len() > 1) {
            return None;
        }
        for t in toks {
            if !kw.contains(&t) {
                kw.push(t);
            }
        }
    }
    (!kw.is_empty()).then(|| kw.join(" "))
}

/// Only keyword (`~arch`), USE and license changes: nothing masked by developers, nothing unkeyworded.
pub fn is_routine(changes: &[Change]) -> bool {
    changes.iter().all(|c| match c.kind {
        Kind::Mask => false,
        Kind::Keyword => !split_entry(&c.entry).1.iter().any(|t| *t == "**"),
        _ => true,
    })
}

/// Appends each plan in its own marked block. Returns the entries written (not comments), per file.
pub fn apply(plans: &[Planned], now_secs: u64) -> std::io::Result<Vec<(PathBuf, String)>> {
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
    Ok(plans
        .iter()
        .flat_map(|p| p.lines.iter().filter(|l| !l.trim_start().starts_with('#')).map(move |l| (p.path.clone(), l.clone())))
        .collect())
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
    cleanup_env_files(portage_dir)?;
    Ok(found)
}

// ---------------------------------------------------------------------------------------------
// Failed-build recovery: a package-scoped env file plus a marked package.env entry

pub const ENV_HEADER: &str = "# >>> port recovery env file (created by port; revert with: sudo port autounmask revert";

/// Env file name for `cp` (flat, under /etc/portage/env/).
pub fn env_file_name(cp: &str) -> String {
    format!("port-{}.conf", cp.replace('/', "_"))
}

/// The change and env-file text that build `cp` with -O2 and without LTO (appended, so these win).
pub fn safe_flags(cp: &str) -> (Change, String) {
    let name = env_file_name(cp);
    let body = format!(
        "{ENV_HEADER} {cp})\n\
         # Appended to your flags; the last -O and -fno-lto win.\n\
         CFLAGS=\"${{CFLAGS}} -O2 -fno-lto\"\n\
         CXXFLAGS=\"${{CXXFLAGS}} -O2 -fno-lto\"\n\
         FCFLAGS=\"${{FCFLAGS}} -O2 -fno-lto\"\n\
         FFLAGS=\"${{FFLAGS}} -O2 -fno-lto\"\n\
         LDFLAGS=\"${{LDFLAGS}} -fno-lto\"\n"
    );
    let change = Change {
        kind: Kind::Env,
        comments: vec![format!("# port: {cp} failed to build; -O2 without LTO for this package only")],
        entry: format!("{cp} {name}"),
    };
    (change, body)
}

/// Writes env files that do not exist yet (never overwrites a file port did not create).
pub fn write_env_file(portage_dir: &Path, cp: &str, body: &str) -> std::io::Result<PathBuf> {
    if !cp.contains('/') || crate::resolver::validate_query(cp).is_err() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("'{cp}' is not category/package")));
    }
    let p = portage_dir.join("env").join(env_file_name(cp));
    if let Ok(t) = std::fs::read_to_string(&p) {
        if !t.starts_with(ENV_HEADER) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} exists and was not created by port", p.display())));
        }
        return Ok(p);
    }
    std::fs::create_dir_all(p.parent().unwrap_or(portage_dir))?;
    std::fs::write(&p, body)?;
    Ok(p)
}

/// Removes env files port created that no package.env entry refers to any more.
pub fn cleanup_env_files(portage_dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let used: Vec<String> = existing_entries(portage_dir, Kind::Env).iter().flat_map(|e| split_entry(e).1.into_iter().map(String::from).collect::<Vec<_>>()).collect();
    let mut removed = Vec::new();
    let Ok(rd) = std::fs::read_dir(portage_dir.join("env")) else { return Ok(removed) };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("port-") || used.contains(&name) {
            continue;
        }
        if std::fs::read_to_string(e.path()).map_or(false, |t| t.starts_with(ENV_HEADER)) {
            std::fs::remove_file(e.path())?;
            removed.push(e.path());
        }
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------------------------
// Tidying: entries port wrote that no longer match anything

/// Where ebuilds live: each repository under `repos_dir`, plus `location =` from repos.conf.
pub fn repo_roots(portage_dir: &Path, repos_dir: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = std::fs::read_dir(repos_dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    let rc = portage_dir.join("repos.conf");
    let files: Vec<PathBuf> = if rc.is_dir() {
        std::fs::read_dir(&rc).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    } else {
        vec![rc]
    };
    for f in files {
        for l in std::fs::read_to_string(&f).unwrap_or_default().lines() {
            if let Some((k, v)) = l.split_once('=') {
                let p = PathBuf::from(v.trim());
                if k.trim() == "location" && p.is_absolute() && !roots.contains(&p) {
                    roots.push(p);
                }
            }
        }
    }
    roots.sort();
    roots
}

/// True when `entry` (written by port) can no longer apply: the package exists in no repository
/// and is not installed, or an exact `=` version is neither available nor installed.
/// Anything that cannot be judged (sets, wildcards, ranges) is never stale.
pub fn is_stale(entry: &str, roots: &[PathBuf], vdb: &Path) -> bool {
    let Some(a) = parse_atom(split_entry(entry).0) else { return false };
    let Some((cat, name)) = a.cp.split_once('/') else { return false };
    let installed: Vec<String> = std::fs::read_dir(vdb.join(cat))
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    let installed_pkg = installed.iter().any(|pv| split_pv(pv).map_or(false, |(n, _)| n == name));
    let in_repo = roots.iter().any(|r| r.join(cat).join(name).is_dir());
    if !in_repo && !installed_pkg {
        return true;
    }
    match (a.op.as_str(), a.version.as_deref()) {
        ("=", Some(v)) if !v.ends_with('*') => {
            let pv = format!("{name}-{v}");
            !installed.contains(&pv) && !roots.iter().any(|r| r.join(cat).join(name).join(format!("{pv}.ebuild")).is_file())
        }
        _ => false,
    }
}

/// Removes stale entries (and their comments) from port-made blocks; drops blocks that become
/// empty and files port created that become empty. Returns (file, removed entries); with
/// `write = false` nothing is changed.
pub fn tidy(portage_dir: &Path, stale: &dyn Fn(&str) -> bool, write: bool) -> std::io::Result<Vec<(PathBuf, Vec<String>)>> {
    remove_entries(portage_dir, &|_, e| stale(e), write)
}

/// Removes the entries (and their comments) inside port-made blocks for which `pick(file, entry)`
/// is true. Lines outside the blocks are never touched; emptied blocks and emptied files port
/// created are removed, as are env files nothing refers to any more.
pub fn remove_entries(portage_dir: &Path, pick: &dyn Fn(&Path, &str) -> bool, write: bool) -> std::io::Result<Vec<(PathBuf, Vec<String>)>> {
    let mut report = Vec::new();
    for (path, _) in find_blocks(portage_dir) {
        let text = std::fs::read_to_string(&path)?;
        let mut out: Vec<String> = Vec::new();
        let mut removed = Vec::new();
        let mut block: Option<(String, Vec<String>, bool)> = None; // header, kept lines, has entries
        let mut pending: Vec<String> = Vec::new();
        for l in text.lines() {
            if l.starts_with(BEGIN) {
                block = Some((l.to_string(), Vec::new(), false));
                continue;
            }
            let Some((head, kept, has)) = block.as_mut() else {
                out.push(l.to_string());
                continue;
            };
            if l.starts_with(END) {
                kept.append(&mut pending);
                if *has {
                    out.push(head.clone());
                    out.append(kept);
                    out.push(l.to_string());
                } else if out.last().map_or(false, |x| x.trim().is_empty()) {
                    out.pop();
                }
                block = None;
            } else if l.trim().is_empty() || l.trim_start().starts_with('#') {
                pending.push(l.to_string());
            } else if pick(&path, l.trim()) {
                removed.push(l.trim().to_string());
                pending.clear();
            } else {
                kept.append(&mut pending);
                kept.push(l.to_string());
                *has = true;
            }
        }
        if let Some((head, mut kept, _)) = block {
            // Unterminated block: keep it exactly as found.
            out.push(head);
            out.append(&mut kept);
            out.append(&mut pending);
        }
        if removed.is_empty() {
            continue;
        }
        if write {
            let mut s = out.join("\n");
            if !s.is_empty() {
                s.push('\n');
            }
            if s.trim().is_empty() && path.file_name().map_or(false, |n| n == FILE_NAME) {
                std::fs::remove_file(&path)?;
            } else {
                std::fs::write(&path, s)?;
            }
        }
        report.push((path, removed));
    }
    if write {
        cleanup_env_files(portage_dir)?;
    }
    Ok(report)
}

/// Entries inside port-made blocks, per file (read-only).
pub fn list_entries(portage_dir: &Path) -> Vec<(PathBuf, Vec<String>)> {
    find_blocks(portage_dir)
        .into_iter()
        .map(|(p, _)| {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let mut inside = false;
            let mut v = Vec::new();
            for l in text.lines() {
                if l.starts_with(BEGIN) {
                    inside = true;
                } else if l.starts_with(END) {
                    inside = false;
                } else if inside && !l.trim().is_empty() && !l.trim_start().starts_with('#') {
                    v.push(l.trim().to_string());
                }
            }
            (p, v)
        })
        .collect()
}

pub fn preview_args(atoms: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ["--pretend", "--verbose"]
        .iter()
        .chain(SUGGEST_ONLY.iter())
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
    let warns: Vec<&String> = plans.iter().flat_map(|p| p.warnings.iter()).collect();
    if !warns.is_empty() {
        s.push_str("\n  Needs your attention:\n");
        for w in warns {
            s.push_str(&format!("    ! {w}\n"));
        }
    }
    s
}

/// Portage arguments that make it print its suggestions without writing anything itself
/// (no ._cfg files, no "Would you like to add these changes" prompt of its own).
pub const SUGGEST_ONLY: [&str; 2] = ["--autounmask=y", "--autounmask-write=n"];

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

    #[test]
    fn atoms_and_versions() {
        assert!(is_version("1.2.3") && is_version("2.0.15-r1") && is_version("1.0a_rc2_p3") && is_version("9999") && is_version("1*"));
        assert!(!is_version("1.") && !is_version("x1") && !is_version("1.0_foo"));
        assert_eq!(split_pv("foo-bar-1.2-r3"), Some(("foo-bar", "1.2-r3")));
        assert_eq!(split_pv("libfoo2-3"), Some(("libfoo2", "3")));
        assert_eq!(split_pv("noversion"), None);
        let a = parse_atom(">=dev-libs/bar-2:0/1[x]").unwrap();
        assert_eq!((a.op.as_str(), a.cp.as_str(), a.version.as_deref()), (">=", "dev-libs/bar", Some("2")));
        assert_eq!(parse_atom("dev-libs/bar:3").unwrap().cp, "dev-libs/bar");
        assert!(parse_atom("@world").is_none());
    }

    #[test]
    fn package_scope_widens_only_testing_keywords() {
        let c = |e: &str| Change { kind: Kind::Keyword, comments: vec![], entry: e.into() };
        assert_eq!(c("=app-editors/micro-2.0.15 ~amd64").scoped_entry(KeywordScope::Package), "app-editors/micro ~amd64");
        assert_eq!(c("=app-editors/micro-9999 **").scoped_entry(KeywordScope::Package), "=app-editors/micro-9999 **");
        assert_eq!(c("=app-editors/micro-2.0.15 ~amd64").scoped_entry(KeywordScope::Version), "=app-editors/micro-2.0.15 ~amd64");
        let u = Change { kind: Kind::Use, comments: vec![], entry: "=a/b-1 foo".into() };
        assert_eq!(u.scoped_entry(KeywordScope::Package), "=a/b-1 foo");
    }

    #[test]
    fn existing_config_anywhere_in_the_directory_counts() {
        let d = tempfile::tempdir().unwrap();
        let pd = d.path();
        std::fs::create_dir_all(pd.join("package.accept_keywords")).unwrap();
        std::fs::write(pd.join("package.accept_keywords/editors"), "app-editors/micro ~amd64 # mine\n").unwrap();
        std::fs::create_dir_all(pd.join("package.use/sub")).unwrap();
        std::fs::write(pd.join("package.use/sub/bar"), ">=dev-libs/bar-2 qux baz -qux\n").unwrap();
        let pl = plan(pd, &parse(&lines(OUT)));
        assert_eq!(pl.len(), 1, "{pl:?}");
        assert_eq!(pl[0].path, pd.join("package.unmask/port-autounmask"));
        assert!(covers("cat/pkg ~amd64 ~x86", "=cat/pkg-1 ~amd64"));
        assert!(!covers("=cat/pkg-1 ~amd64", "cat/pkg ~amd64"));
        assert!(!covers("cat/pkg foo", "cat/pkg bar"));
    }

    #[test]
    fn risky_changes_are_flagged() {
        let ch = parse(&lines(OUT));
        assert!(!is_routine(&ch));
        assert!(is_routine(&ch[..2]));
        let d = tempfile::tempdir().unwrap();
        let pl = plan(d.path(), &ch);
        let mask = pl.iter().find(|p| p.path.ends_with("package.unmask/port-autounmask")).unwrap();
        assert_eq!(mask.warnings, ["x/y: masked by the Gentoo developers: masked for testing"]);
        assert!(render(&pl).contains("Needs your attention"));
        let live = Change { kind: Kind::Keyword, comments: vec![], entry: "=a/b-9999 **".into() };
        assert!(!is_routine(&[live.clone()]) && live.warning().unwrap().contains("no keywords"));
    }

    #[test]
    fn tidy_removes_only_stale_entries() {
        let d = tempfile::tempdir().unwrap();
        let pd = d.path().join("etc/portage");
        let repo = d.path().join("repos/gentoo");
        let vdb = d.path().join("vdb");
        std::fs::create_dir_all(repo.join("app-editors/micro")).unwrap();
        std::fs::write(repo.join("app-editors/micro/micro-2.0.16.ebuild"), "").unwrap();
        std::fs::create_dir_all(vdb.join("dev-libs/bar-2")).unwrap();
        std::fs::create_dir_all(pd.join("package.accept_keywords")).unwrap();
        std::fs::write(pd.join("package.accept_keywords/mine"), "=app-editors/micro-1.0 ~amd64\n").unwrap();
        let ch = vec![
            Change { kind: Kind::Keyword, comments: vec!["# old".into()], entry: "=app-editors/micro-2.0.15 ~amd64".into() },
            Change { kind: Kind::Keyword, comments: vec![], entry: "=app-editors/micro-2.0.16 ~amd64".into() },
            Change { kind: Kind::Keyword, comments: vec![], entry: "=dev-libs/bar-2 ~amd64".into() },
            Change { kind: Kind::Use, comments: vec![], entry: "gone/pkg foo".into() },
        ];
        apply(&plan(&pd, &ch), 0).unwrap();
        let roots = repo_roots(&pd, &d.path().join("repos"));
        let stale = |e: &str| is_stale(e, &roots, &vdb);
        let r = tidy(&pd, &stale, false).unwrap();
        let removed: Vec<&String> = r.iter().flat_map(|(_, v)| v.iter()).collect();
        assert_eq!(removed, ["=app-editors/micro-2.0.15 ~amd64", "gone/pkg foo"]);
        tidy(&pd, &stale, true).unwrap();
        let kw = std::fs::read_to_string(pd.join("package.accept_keywords/port-autounmask")).unwrap();
        assert!(!kw.contains("2.0.15") && !kw.contains("# old") && kw.contains("2.0.16") && kw.contains("dev-libs/bar-2"));
        assert!(!pd.join("package.use/port-autounmask").exists(), "emptied port file is removed");
        assert_eq!(std::fs::read_to_string(pd.join("package.accept_keywords/mine")).unwrap(), "=app-editors/micro-1.0 ~amd64\n", "user files untouched");
        assert!(tidy(&pd, &stale, false).unwrap().is_empty());
        assert_eq!(list_entries(&pd).iter().map(|(_, v)| v.len()).sum::<usize>(), 2);
    }
}
