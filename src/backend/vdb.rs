//! Installed-package database (/var/db/pkg), read directly.
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPkg {
    pub category: String,
    pub name: String,
    pub version: String,
    pub slot: String,
    pub repo: String,
}

impl InstalledPkg {
    pub fn atom(&self) -> String {
        format!("{}/{}", self.category, self.name)
    }
}

/// Splits "foo-bar-1.2.3-r1" into ("foo-bar", "1.2.3-r1").
pub fn split_pf(pf: &str) -> Option<(String, String)> {
    let bytes = pf.as_bytes();
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        if bytes[i] == b'-' && bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
            return Some((pf[..i].to_string(), pf[i + 1..].to_string()));
        }
    }
    None
}

pub fn scan(vdb: &Path) -> Vec<InstalledPkg> {
    let mut out = Vec::new();
    let Ok(cats) = std::fs::read_dir(vdb) else {
        return out;
    };
    for cat in cats.flatten() {
        let cname = cat.file_name().to_string_lossy().into_owned();
        if cname.starts_with('.') || !cat.path().is_dir() {
            continue;
        }
        let Ok(pkgs) = std::fs::read_dir(cat.path()) else {
            continue;
        };
        for p in pkgs.flatten() {
            let pf = p.file_name().to_string_lossy().into_owned();
            if pf.starts_with('.') || pf.starts_with("-MERGING-") {
                continue;
            }
            if let Some((name, version)) = split_pf(&pf) {
                let read = |f: &str| std::fs::read_to_string(p.path().join(f)).map(|t| t.trim().to_string()).unwrap_or_default();
                let slot = read("SLOT").split('/').next().unwrap_or("").to_string();
                out.push(InstalledPkg {
                    category: cname.clone(),
                    name,
                    version,
                    slot,
                    repo: read("repository"),
                });
            }
        }
    }
    out.sort_by(|a, b| atom_cmp(a, b).then_with(|| a.version.cmp(&b.version)));
    out
}

/// One value Portage recorded for an installed package (`SLOT`, `USE`, `IUSE`, `repository`,
/// `CFLAGS`, `BUILD_TIME`, `RDEPEND`, ...), whitespace-trimmed; `None` when the file is absent.
pub fn read_var(pkg_dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(pkg_dir.join(name)).ok().map(|t| t.trim().to_string())
}

/// Installed packages from directory names only (category, name, version): no file inside is
/// read, so slot and repository are empty. For lookups that need names and versions only.
pub fn scan_names(vdb: &Path) -> Vec<InstalledPkg> {
    walk(vdb, false)
}

/// `scan_names` plus each package's SLOT (one small read each; no other file).
pub fn scan_slots(vdb: &Path) -> Vec<InstalledPkg> {
    walk(vdb, true)
}

/// Installed packages with SLOT and repository, plus each one's recorded IUSE by `cat/pf`
/// (absent when the entry has neither IUSE nor USE)
/// (`port update --fast`). The three small reads per package run on several threads.
pub fn scan_with_iuse(vdb: &Path) -> (Vec<InstalledPkg>, std::collections::HashMap<String, String>) {
    let mut dirs: Vec<(String, String, String, std::path::PathBuf)> = Vec::new();
    for cat in std::fs::read_dir(vdb).into_iter().flatten().flatten() {
        let c = cat.file_name();
        let Some(c) = c.to_str().filter(|c| !c.starts_with('.')) else { continue };
        for p in std::fs::read_dir(cat.path()).into_iter().flatten().flatten() {
            let pf = p.file_name();
            let Some(pf) = pf.to_str().filter(|pf| !pf.starts_with('.') && !pf.starts_with("-MERGING-")) else { continue };
            if !p.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if let Some((name, version)) = split_pf(pf) {
                dirs.push((c.to_string(), name, version, p.path()));
            }
        }
    }
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let chunk = dirs.len().div_ceil(workers).max(1);
    let read = |d: &[(String, String, String, std::path::PathBuf)]| -> Vec<(InstalledPkg, Option<String>)> {
        d.iter()
            .map(|(c, n, v, path)| {
                let slot = read_var(path, "SLOT").map(|s| s.split('/').next().unwrap_or("").to_string()).unwrap_or_default();
                let pkg = InstalledPkg { category: c.clone(), name: n.clone(), version: v.clone(), slot, repo: read_var(path, "repository").unwrap_or_default() };
                // no IUSE file: empty IUSE, unless USE is missing too (not a complete entry)
                let iuse = read_var(path, "IUSE").or_else(|| path.join("USE").is_file().then(String::new));
                (pkg, iuse)
            })
            .collect()
    };
    let parts: Vec<Vec<(InstalledPkg, Option<String>)>> = std::thread::scope(|s| {
        let hs: Vec<_> = dirs.chunks(chunk).map(|d| s.spawn(move || read(d))).collect();
        hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut iuse = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(dirs.len());
    for (p, i) in parts.into_iter().flatten() {
        if let Some(i) = i {
            iuse.insert(format!("{}/{}-{}", p.category, p.name, p.version), i);
        }
        out.push(p);
    }
    out.sort_by(|a, b| atom_cmp(a, b).then_with(|| a.version.cmp(&b.version)));
    (out, iuse)
}

fn walk(vdb: &Path, slots: bool) -> Vec<InstalledPkg> {
    // same walk as `instances`, without building a path and a "cat/pf" string per package
    let mut out = Vec::new();
    for cat in std::fs::read_dir(vdb).into_iter().flatten().flatten() {
        let c = cat.file_name();
        let Some(c) = c.to_str().filter(|c| !c.starts_with('.')) else { continue };
        for p in std::fs::read_dir(cat.path()).into_iter().flatten().flatten() {
            let pf = p.file_name();
            let Some(pf) = pf.to_str().filter(|pf| !pf.starts_with('.') && !pf.starts_with("-MERGING-")) else { continue };
            if !p.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            if let Some((name, version)) = split_pf(pf) {
                let slot = if slots { read_var(&p.path(), "SLOT").map(|s| s.split('/').next().unwrap_or("").to_string()).unwrap_or_default() } else { String::new() };
                out.push(InstalledPkg { category: c.to_string(), name, version, slot, repo: String::new() });
            }
        }
    }
    out.sort_by(|a, b| atom_cmp(a, b).then_with(|| a.version.cmp(&b.version)));
    out
}

/// `a.atom().cmp(&b.atom())` without building the strings.
fn atom_cmp(a: &InstalledPkg, b: &InstalledPkg) -> std::cmp::Ordering {
    fn key(p: &InstalledPkg) -> impl Iterator<Item = u8> + '_ {
        p.category.bytes().chain(std::iter::once(b'/')).chain(p.name.bytes())
    }
    key(a).cmp(key(b))
}

/// `BUILD_TIME` of an installed package (one small read).
pub fn build_time(pkg_dir: &Path) -> Option<u64> {
    read_var(pkg_dir, "BUILD_TIME").and_then(|t| t.parse().ok())
}

/// Directory of every installed instance, `(cpv, dir)`, without reading any file inside.
pub fn instances(vdb: &Path) -> Vec<(String, std::path::PathBuf)> {
    let mut out = Vec::new();
    for cat in std::fs::read_dir(vdb).into_iter().flatten().flatten() {
        let c = cat.file_name().to_string_lossy().into_owned();
        if c.starts_with('.') {
            continue;
        }
        for p in std::fs::read_dir(cat.path()).into_iter().flatten().flatten() {
            let pf = p.file_name().to_string_lossy().into_owned();
            // file_type comes from the directory listing itself: no stat per package
            if pf.starts_with('.') || pf.starts_with("-MERGING-") || !p.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            out.push((format!("{c}/{pf}"), p.path()));
        }
    }
    out.sort();
    out
}

/// `CONTENTS` entries: (`obj` | `sym` | `dir` | `fif` | `dev`, path). Symlink targets are dropped.
pub fn contents(pkg_dir: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(pkg_dir.join("CONTENTS")).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (kind, rest) = l.split_once(' ')?;
            let path = match kind {
                // obj <path> <md5> <mtime>: the path may contain spaces
                "obj" => rest.rsplitn(3, ' ').nth(2)?,
                // sym <path> -> <target> <mtime>
                "sym" => rest.split(" -> ").next()?,
                _ => rest,
            };
            Some((kind.to_string(), path.to_string()))
        })
        .collect()
}

/// Installed packages whose CONTENTS list `path` (what `qfile` / `equery belongs` answer), read
/// directly from the vdb. Directories are shared, so they are reported only when asked for exactly.
pub fn owners(vdb: &Path, path: &str) -> Vec<String> {
    let want = path.trim_end_matches('/');
    instances(vdb)
        .into_iter()
        .filter(|(_, dir)| {
            // cheap pre-filter before splitting lines
            std::fs::read_to_string(dir.join("CONTENTS")).is_ok_and(|t| t.contains(want)) && contents(dir).iter().any(|(_, p)| p == want)
        })
        .map(|(cpv, _)| cpv)
        .collect()
}

pub const DEP_VARS: [&str; 5] = ["DEPEND", "RDEPEND", "BDEPEND", "PDEPEND", "IDEPEND"];

/// Package atoms in a dependency string (USE conditionals, `||` groups and parentheses skipped;
/// blockers dropped). In the vdb, conditionals are already resolved for the installed USE flags.
pub fn dep_atoms(deps: &str) -> Vec<String> {
    deps.split_whitespace()
        .filter(|t| !matches!(*t, "(" | ")" | "||") && !t.ends_with('?') && !t.starts_with('!') && t.contains('/'))
        .map(String::from)
        .collect()
}

/// Dependencies Portage recorded for an installed package, per variable that is non-empty.
pub fn deps_of(pkg_dir: &Path) -> Vec<(&'static str, Vec<String>)> {
    DEP_VARS
        .iter()
        .filter_map(|v| read_var(pkg_dir, v).map(|t| (*v, dep_atoms(&t))))
        .filter(|(_, a)| !a.is_empty())
        .collect()
}

/// Installed packages that depend on `cp` (any version), with the variables naming it:
/// what `qdepends -Q` / `equery depends` answer, from the vdb only.
pub fn reverse_deps(vdb: &Path, cp: &str) -> Vec<(String, Vec<&'static str>)> {
    let mut out = Vec::new();
    for (cpv, dir) in instances(vdb) {
        let mut via = Vec::new();
        for v in DEP_VARS {
            let Some(t) = read_var(&dir, v) else { continue };
            if !t.contains(cp) {
                continue;
            }
            if dep_atoms(&t).iter().any(|a| crate::workflow::autounmask::parse_atom(a).is_some_and(|x| x.cp == cp)) {
                via.push(v);
            }
        }
        if !via.is_empty() {
            out.push((cpv, via));
        }
    }
    out
}

/// True while Portage is merging `cat/pn` (its `-MERGING-<pf>` directory exists): the vdb entry
/// is in transition, so "not installed" would be a wrong answer.
pub fn being_merged(vdb: &Path, cp: &str) -> bool {
    let Some((cat, pn)) = cp.split_once('/') else { return false };
    std::fs::read_dir(vdb.join(cat)).into_iter().flatten().flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .strip_prefix("-MERGING-")
            .and_then(|pf| split_pf(pf).map(|(n, _)| n == pn))
            .unwrap_or(false)
    })
}

/// Variables Portage may record about the build.
pub const RECORDED_VARS: [&str; 5] = ["CFLAGS", "CXXFLAGS", "LDFLAGS", "FFLAGS", "FCFLAGS"];

/// Where a recorded variable lives, in order: `build-info/<VAR>` (GLEP 64 layout), then the
/// legacy `<VAR>` file directly in the package directory. Never `environment.bz2`: that is
/// the pre-build environment, not the post-filter compiler flags.
pub fn recorded_flag(pkg_dir: &Path, var: &str) -> Option<(std::path::PathBuf, String)> {
    for p in [pkg_dir.join("build-info").join(var), pkg_dir.join(var)] {
        if let Ok(t) = std::fs::read_to_string(&p) {
            return Some((p, t.trim().to_string()));
        }
    }
    None
}

pub fn pkg_dir(vdb: &Path, category: &str, name: &str, version: &str) -> std::path::PathBuf {
    vdb.join(category).join(format!("{name}-{version}"))
}

pub fn versions_of(installed: &[InstalledPkg], atom: &str) -> Vec<String> {
    installed
        .iter()
        .filter(|p| p.atom() == atom)
        .map(|p| p.version.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_versions() {
        assert_eq!(split_pf("neovim-0.9.5"), Some(("neovim".into(), "0.9.5".into())));
        assert_eq!(split_pf("gcc-config-2.11-r1"), Some(("gcc-config".into(), "2.11-r1".into())));
        assert_eq!(split_pf("noversion"), None);
    }

    #[test]
    fn scans_tree() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("app-editors/vim-9.1.0")).unwrap();
        std::fs::create_dir_all(d.path().join("app-editors/vim-core-9.1.0")).unwrap();
        let v = scan(d.path());
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].atom(), "app-editors/vim");
        assert_eq!(v[1].name, "vim-core");
    }

    #[test]
    fn native_contents_owners_and_dependencies() {
        let d = tempfile::tempdir().unwrap();
        let vim = d.path().join("app-editors/vim-9.1");
        let core = d.path().join("app-editors/vim-core-9.1");
        let lib = d.path().join("dev-libs/libsodium-1.0.20");
        for p in [&vim, &core, &lib] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(vim.join("CONTENTS"), "dir /usr/bin\nobj /usr/bin/vim 0123abcd 1700000000\nsym /usr/bin/vi -> vim 1700000000\nobj /usr/share/my file.txt ffff 1\n").unwrap();
        std::fs::write(core.join("CONTENTS"), "dir /usr/bin\nobj /usr/share/vim/vimrc aa 1\n").unwrap();
        std::fs::write(vim.join("RDEPEND"), ">=app-editors/vim-core-9.1 sys-libs/ncurses:0= !app-editors/vim-classic\n").unwrap();
        std::fs::write(vim.join("DEPEND"), "|| ( dev-libs/libsodium:= dev-libs/other ) crypt? ( x/y )\n").unwrap();
        std::fs::write(vim.join("USE"), "acl crypt\n").unwrap();
        assert_eq!(owners(d.path(), "/usr/bin/vim"), ["app-editors/vim-9.1"]);
        assert_eq!(owners(d.path(), "/usr/bin/vi"), ["app-editors/vim-9.1"]);
        assert_eq!(owners(d.path(), "/usr/share/my file.txt"), ["app-editors/vim-9.1"]);
        assert_eq!(owners(d.path(), "/usr/bin/").len(), 2, "shared directory");
        assert!(owners(d.path(), "/usr/bin/vimx").is_empty());
        assert_eq!(reverse_deps(d.path(), "app-editors/vim-core"), [("app-editors/vim-9.1".to_string(), vec!["RDEPEND"])]);
        assert_eq!(reverse_deps(d.path(), "dev-libs/libsodium"), [("app-editors/vim-9.1".to_string(), vec!["DEPEND"])]);
        assert!(reverse_deps(d.path(), "app-editors/vim-classic").is_empty(), "blockers are not dependencies");
        let deps = deps_of(&vim);
        assert_eq!(deps[0].0, "DEPEND");
        assert_eq!(deps[0].1, ["dev-libs/libsodium:=", "dev-libs/other", "x/y"]);
        assert_eq!(read_var(&vim, "USE").as_deref(), Some("acl crypt"));
        assert_eq!(read_var(&vim, "BUILD_TIME"), None);
        std::fs::create_dir_all(d.path().join("dev-libs/-MERGING-libsodium-1.0.21")).unwrap();
        assert!(being_merged(d.path(), "dev-libs/libsodium"));
        assert!(!being_merged(d.path(), "app-editors/vim"));
    }
}
