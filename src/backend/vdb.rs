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
        if bytes[i] == b'-' && bytes.get(i + 1).map_or(false, |c| c.is_ascii_digit()) {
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
    out.sort_by(|a, b| a.atom().cmp(&b.atom()).then(a.version.cmp(&b.version)));
    out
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
}
