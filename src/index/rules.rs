//! Visibility the way Portage decides it for the common cases: ACCEPT_KEYWORDS plus
//! package.accept_keywords, and package.mask (repositories, profile stack, /etc/portage) minus
//! package.unmask. Licenses and REQUIRED_USE are not checked (eix does not either).
use super::atom::MaskAtom;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const VISIBLE: u8 = 0;
pub const TESTING: u8 = 1;
pub const NO_KEYWORD: u8 = 2;
pub const MASKED: u8 = 3;

/// Every file Portage reads for a config name: the file itself, or a directory read recursively
/// (hidden files and editor backups skipped), sorted.
pub fn config_files(p: &Path) -> Vec<PathBuf> {
    if p.is_file() {
        return vec![p.to_path_buf()];
    }
    let mut out = Vec::new();
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.ends_with('~') {
                continue;
            }
            let path = e.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Non-comment entries of the files behind `p`.
fn entries(p: &Path) -> Vec<String> {
    config_files(p)
        .iter()
        .flat_map(|f| std::fs::read_to_string(f).unwrap_or_default().lines().map(|l| l.split('#').next().unwrap_or("").trim().to_string()).filter(|l| !l.is_empty()).collect::<Vec<_>>())
        .collect()
}

/// Atoms looked up by `cat/pkg`, plus the wildcard ones that have to be tried on every package.
#[derive(Debug, Default)]
struct AtomSet<T> {
    by_cp: HashMap<String, Vec<(MaskAtom, T)>>,
    wild: Vec<(MaskAtom, T)>,
}

impl<T> AtomSet<T> {
    fn add(&mut self, a: MaskAtom, t: T) {
        match a.cp() {
            Some(cp) => self.by_cp.entry(cp).or_default().push((a, t)),
            None => self.wild.push((a, t)),
        }
    }
    fn matching<'a>(&'a self, cp: &str, cat: &'a str, pn: &'a str, v: &'a str, slot: &'a str, repo: &'a str) -> impl Iterator<Item = &'a T> + 'a {
        self.by_cp.get(cp).into_iter().flatten().chain(self.wild.iter()).filter(move |(a, _)| a.matches(cat, pn, v, slot, repo)).map(|(_, t)| t)
    }
}

pub struct Rules {
    accept: Vec<String>,
    arch: String,
    keywords: AtomSet<Vec<String>>,
    /// The repository a mask is limited to (None: every repository).
    masks: AtomSet<Option<String>>,
    unmasks: AtomSet<()>,
}

/// Masks from a stack of files, oldest first; `-atom` drops an earlier identical entry.
fn stacked(lines: impl Iterator<Item = String>, into: &mut Vec<String>) {
    for l in lines {
        match l.strip_prefix('-') {
            Some(undo) => into.retain(|x| x != undo),
            None => into.push(l),
        }
    }
}

impl Rules {
    /// `main_repo`: the repository every other one has as a master (gentoo); its
    /// profiles/package.mask applies to all of them, an overlay's only to its own packages.
    pub fn load(portage_dir: &Path, profile_dirs: &[PathBuf], repos: &[(String, PathBuf)], main_repo: &str, accept_keywords: &str, arch: &str) -> Rules {
        let mut r = Rules { accept: accept_keywords.split_whitespace().map(String::from).collect(), arch: arch.to_string(), keywords: AtomSet::default(), masks: AtomSet::default(), unmasks: AtomSet::default() };
        for name in ["package.accept_keywords", "package.keywords"] {
            for e in entries(&portage_dir.join(name)) {
                let mut it = e.split_whitespace();
                let Some(a) = it.next().and_then(MaskAtom::parse) else { continue };
                let mut kws: Vec<String> = it.map(String::from).collect();
                if kws.is_empty() {
                    kws.push(format!("~{arch}"));
                }
                r.keywords.add(a, kws);
            }
        }
        for (name, loc) in repos {
            let scope = (name != main_repo).then(|| name.clone());
            for e in entries(&loc.join("profiles/package.mask")) {
                if let Some(a) = MaskAtom::parse(&e) {
                    r.masks.add(a, scope.clone());
                }
            }
        }
        let mut stack = Vec::new();
        for d in profile_dirs {
            stacked(entries(&d.join("package.mask")).into_iter(), &mut stack);
        }
        stacked(entries(&portage_dir.join("package.mask")).into_iter(), &mut stack);
        for e in stack {
            if let Some(a) = MaskAtom::parse(&e) {
                r.masks.add(a, None);
            }
        }
        for e in entries(&portage_dir.join("package.unmask")) {
            if let Some(a) = MaskAtom::parse(&e) {
                r.unmasks.add(a, ());
            }
        }
        r
    }

    pub fn visibility(&self, cat: &str, pn: &str, version: &str, slot: &str, repo: &str, keywords: &str) -> u8 {
        let cp = format!("{cat}/{pn}");
        let masked = self.masks.matching(&cp, cat, pn, version, slot, repo).any(|scope| scope.as_deref().is_none_or(|s| s == repo));
        if masked && self.unmasks.matching(&cp, cat, pn, version, slot, repo).next().is_none() {
            return MASKED;
        }
        let extra: Vec<&String> = self.keywords.matching(&cp, cat, pn, version, slot, repo).flatten().collect();
        let accepted = |k: &str| self.accept.iter().chain(extra.iter().copied()).any(|a| a == k);
        let kws: Vec<&str> = keywords.split_whitespace().filter(|k| !k.starts_with('-')).collect();
        let ok = accepted("**") || kws.iter().any(|k| accepted(k)) || (accepted("~*") && kws.iter().any(|k| k.starts_with('~'))) || (accepted("*") && kws.iter().any(|k| !k.starts_with('~')));
        if ok {
            VISIBLE
        } else if kws.contains(&format!("~{}", self.arch).as_str()) {
            TESTING
        } else {
            NO_KEYWORD
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_masks_and_unmasks() {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, t: &str| {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w("etc/package.accept_keywords/x", "app-misc/testing\n=app-misc/live-9999 **\n# comment\n");
        w("etc/package.mask", ">=app-misc/new-2\n");
        w("etc/package.unmask", "=app-misc/gentoo-masked-1\n");
        w("gentoo/profiles/package.mask", "app-misc/gentoo-masked\napp-misc/old\n");
        w("guru/profiles/package.mask", "app-misc/guru-masked\n");
        w("prof/base/package.mask", "app-misc/profile-masked\napp-misc/unmasked-by-child\n");
        w("prof/child/package.mask", "-app-misc/unmasked-by-child\n");
        let repos = vec![("gentoo".to_string(), d.path().join("gentoo")), ("guru".to_string(), d.path().join("guru"))];
        let r = Rules::load(&d.path().join("etc"), &[d.path().join("prof/base"), d.path().join("prof/child")], &repos, "gentoo", "amd64", "amd64");
        let v = |pn: &str, ver: &str, repo: &str, kw: &str| r.visibility("app-misc", pn, ver, "0", repo, kw);
        assert_eq!(v("stable", "1", "gentoo", "amd64 ~arm64"), VISIBLE);
        assert_eq!(v("stable", "1", "gentoo", "~amd64"), TESTING);
        assert_eq!(v("stable", "1", "gentoo", "~arm64"), NO_KEYWORD);
        assert_eq!(v("testing", "1", "gentoo", "~amd64"), VISIBLE, "package.accept_keywords without keywords = ~arch");
        assert_eq!(v("live", "9999", "gentoo", ""), VISIBLE, "** accepts no keywords at all");
        assert_eq!(v("new", "2", "gentoo", "amd64"), MASKED);
        assert_eq!(v("new", "1", "gentoo", "amd64"), VISIBLE);
        assert_eq!(v("old", "1", "guru", "amd64"), MASKED, "the main repository's masks apply to overlays too");
        assert_eq!(v("guru-masked", "1", "gentoo", "amd64"), VISIBLE, "an overlay's masks only cover its own packages");
        assert_eq!(v("guru-masked", "1", "guru", "amd64"), MASKED);
        assert_eq!(v("gentoo-masked", "1", "gentoo", "amd64"), VISIBLE, "package.unmask");
        assert_eq!(v("profile-masked", "1", "gentoo", "amd64"), MASKED);
        assert_eq!(v("unmasked-by-child", "1", "gentoo", "amd64"), VISIBLE, "-atom in a child profile");
    }
}
