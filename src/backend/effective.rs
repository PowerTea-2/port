//! Effective build flags for one package.
//! `portageq envvar` returns only the global value; per-package `package.env` entries
//! override it, so append mode must never be computed from the global value alone.
use crate::runner::executor::Executor;
use crate::workflow::rebuild::Var;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageEnvHit {
    pub file: PathBuf,
    pub line: String,
}

/// `cat/pn` named by a package.env atom (operators, version, slot, repo and USE deps removed).
fn atom_cat_pn(atom: &str) -> Option<String> {
    let had_op = atom.starts_with(|c: char| "=<>~!".contains(c));
    let mut s = atom.trim_start_matches(|c: char| "=<>~!".contains(c));
    if let Some(i) = s.find('[') {
        s = &s[..i];
    }
    s = s.split("::").next().unwrap_or(s);
    s = s.split(':').next().unwrap_or(s);
    s = s.trim_end_matches('*');
    let (cat, rest) = s.split_once('/')?;
    if had_op {
        let (pn, _) = crate::backend::vdb::split_pf(rest)?;
        Some(format!("{cat}/{pn}"))
    } else {
        Some(format!("{cat}/{rest}"))
    }
}

fn collect_files(p: &Path, out: &mut Vec<PathBuf>, depth: u8) {
    if p.is_dir() {
        if depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(p) else { return };
        let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        v.sort();
        for c in v {
            let name = c.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name.starts_with('.') || name.ends_with('~') {
                continue;
            }
            collect_files(&c, out, depth - 1);
        }
    } else if p.is_file() {
        out.push(p.to_path_buf());
    }
}

/// Entries in `package.env` and `package.env.d/*` that name this package.
pub fn package_env_hits(etc_portage: &Path, cat_pn: &str) -> Vec<PackageEnvHit> {
    let mut files = Vec::new();
    collect_files(&etc_portage.join("package.env"), &mut files, 4);
    collect_files(&etc_portage.join("package.env.d"), &mut files, 4);
    let mut hits = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(atom) = line.split_whitespace().next() else { continue };
            if atom_cat_pn(atom).as_deref() == Some(cat_pn) {
                hits.push(PackageEnvHit { file: f.clone(), line: line.to_string() });
            }
        }
    }
    hits
}

/// Value of `VAR="..."` from `emerge --info` output.
pub fn parse_emerge_info_var(text: &str, var: &str) -> Option<String> {
    let prefix = format!("{var}=\"");
    text.lines()
        .find_map(|l| l.trim().strip_prefix(&prefix).and_then(|r| r.strip_suffix('"')).map(str::to_string))
}

/// Effective value of `var` for `atom`.
/// - package.env entry present: ask `emerge --info --verbose <atom>`; if that fails, refuse
///   unless `trust_global` (the caller then explicitly accepts the global value).
/// - no entry: the global value from portageq is the effective one.
pub fn effective_value(
    exec: &Executor,
    etc_portage: &Path,
    cat_pn: &str,
    atom: &str,
    var: Var,
    trust_global: bool,
) -> Result<String, String> {
    let hits = package_env_hits(etc_portage, cat_pn);
    if hits.is_empty() || trust_global {
        return crate::backend::portageq::envvar(exec, var.name());
    }
    let shown: Vec<String> = hits.iter().map(|h| format!("{}: {}", h.file.display(), h.line)).collect();
    let info = exec
        .capture_env(
            "emerge",
            &["--info".into(), "--verbose".into(), "--color=n".into(), atom.into()],
            &[("LC_ALL".into(), "C".into())],
        )
        .map_err(|e| e.to_string());
    let from_info = match info {
        Ok(r) if r.outcome.success() => parse_emerge_info_var(&r.stdout, var.name()),
        _ => None,
    };
    from_info.ok_or_else(|| {
        format!(
            "{cat_pn} has a package.env override ({}) and the effective {} could not be read from `emerge --info`; refusing to append to the global value. Pass --trust-global to append to the global value anyway",
            shown.join("; "),
            var.name()
        )
    })
}
