//! The @system set from the profile stack: `packages` files (`*atom` adds, `-*atom` removes),
//! parents first (`parent` files: a relative path or `repo:path`), then /etc/portage/profile.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The profile directories in the order Portage stacks them (parents first), then
/// `/etc/portage/profile`; None when `make.profile` cannot be resolved.
pub fn dirs(portage_dir: &Path, repos: &[crate::backend::repos::Repo]) -> Option<Vec<PathBuf>> {
    let top = std::fs::canonicalize(portage_dir.join("make.profile")).ok()?;
    let mut order = Vec::new();
    stack(&top, repos, &mut order, 0);
    order.push(portage_dir.join("profile"));
    Some(order)
}

/// `cat/pn` of every @system package, or None when the profile cannot be read.
pub fn system_set(portage_dir: &Path, repos: &[crate::backend::repos::Repo]) -> Option<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    for dir in dirs(portage_dir, repos)? {
        for l in std::fs::read_to_string(dir.join("packages")).unwrap_or_default().lines().map(str::trim) {
            let (remove, atom) = match l.strip_prefix("-*") {
                Some(a) => (true, a),
                None => match l.strip_prefix('*') {
                    Some(a) => (false, a),
                    None => continue,
                },
            };
            let Some(cp) = crate::workflow::autounmask::parse_atom(atom).map(|a| a.cp) else { continue };
            if remove {
                set.remove(&cp);
            } else {
                set.insert(cp);
            }
        }
    }
    Some(set)
}

/// Depth-first: every parent before the profile itself, each directory once.
fn stack(dir: &Path, repos: &[crate::backend::repos::Repo], out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 32 || out.iter().any(|d| d == dir) {
        return;
    }
    for l in std::fs::read_to_string(dir.join("parent")).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let p = match l.split_once(':') {
            Some((repo, rel)) if !l.starts_with('/') => match repos.iter().find(|r| r.name == repo).and_then(|r| r.location.clone()) {
                Some(loc) => loc.join("profiles").join(rel),
                None => continue,
            },
            _ => dir.join(l),
        };
        if let Ok(p) = std::fs::canonicalize(p) {
            stack(&p, repos, out, depth + 1);
        }
    }
    out.push(dir.to_path_buf());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parents_first_with_removals_and_repo_syntax() {
        let d = tempfile::tempdir().unwrap();
        let prof = d.path().join("repo/profiles");
        let w = |p: &str, t: &str| {
            let f = prof.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        };
        w("base/packages", "*sys-apps/coreutils\n*app-arch/bzip2\n*>=sys-apps/which-2\n# comment\nsys-apps/notsystem\n");
        w("arch/parent", "../base\n");
        w("arch/packages", "-*app-arch/bzip2\n");
        w("desktop/parent", "gentoo:arch\n");
        w("desktop/packages", "*sys-apps/systemd-utils\n");
        let etc = d.path().join("etc/portage");
        std::fs::create_dir_all(etc.join("profile")).unwrap();
        std::fs::write(etc.join("profile/packages"), "*app-editors/vim\n").unwrap();
        std::os::unix::fs::symlink(prof.join("desktop"), etc.join("make.profile")).unwrap();
        let repos = vec![crate::backend::repos::Repo { name: "gentoo".into(), location: Some(d.path().join("repo")), sync_type: "rsync".into(), synced: true, auto_sync: true }];
        let s = system_set(&etc, &repos).unwrap();
        assert_eq!(s.into_iter().collect::<Vec<_>>(), ["app-editors/vim", "sys-apps/coreutils", "sys-apps/systemd-utils", "sys-apps/which"]);
        assert!(system_set(&d.path().join("none"), &repos).is_none(), "no profile: unknown, not empty");
    }
}
