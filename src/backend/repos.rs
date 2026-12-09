//! repos.conf, read the way Portage layers it: Portage's defaults first, then /etc/portage/repos.conf
//! (a file, or a directory of files in name order); later keys override earlier ones per section.
use std::path::{Path, PathBuf};

/// Portage's built-in defaults (defines `[gentoo]` when /etc/portage does not).
pub const DEFAULTS: &str = "/usr/share/portage/config/repos.conf";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Repo {
    pub name: String,
    pub location: Option<PathBuf>,
    /// `sync-type` as written (`rsync`, `git`, ...); empty for a local repository.
    pub sync_type: String,
    /// Has a `sync-type`: `emaint sync` updates it. Without one it is a local repository.
    pub synced: bool,
    /// `auto-sync = no` keeps `emaint sync --auto` away from it.
    pub auto_sync: bool,
}

/// The repositories defined in `files` (`[DEFAULT]` excluded), in first-seen order.
pub fn parse(files: &[PathBuf]) -> Vec<Repo> {
    let mut out: Vec<Repo> = Vec::new();
    for f in files {
        let mut cur: Option<usize> = None;
        for l in std::fs::read_to_string(f).unwrap_or_default().lines().map(str::trim) {
            if let Some(name) = l.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                cur = (name != "DEFAULT").then(|| match out.iter().position(|r| r.name == name) {
                    Some(i) => i,
                    None => {
                        out.push(Repo { name: name.to_string(), auto_sync: true, ..Default::default() });
                        out.len() - 1
                    }
                });
            } else if let (Some(i), Some((k, v))) = (cur, l.split_once('=')) {
                let v = v.trim();
                match k.trim() {
                    "location" => out[i].location = Some(PathBuf::from(v)),
                    "sync-type" => {
                        out[i].synced = !v.is_empty();
                        out[i].sync_type = v.to_string();
                    }
                    "auto-sync" => out[i].auto_sync = !matches!(v.to_ascii_lowercase().as_str(), "no" | "false" | "0"),
                    _ => {}
                }
            }
        }
    }
    out
}

/// `defaults`, then `<portage_dir>/repos.conf`.
pub fn load(defaults: &Path, portage_dir: &Path) -> Vec<Repo> {
    let rc = portage_dir.join("repos.conf");
    let mut files: Vec<PathBuf> = if rc.is_dir() { std::fs::read_dir(&rc).into_iter().flatten().flatten().map(|e| e.path()).collect() } else { vec![rc] };
    files.sort();
    files.insert(0, defaults.to_path_buf());
    parse(&files)
}

/// Names of the repositories `port update` syncs (`emaint sync --auto`).
pub fn synced_names(defaults: &Path, portage_dir: &Path) -> Vec<String> {
    load(defaults, portage_dir).into_iter().filter(|r| r.synced && r.auto_sync).map(|r| r.name).collect()
}

/// Locations of local repositories (no `sync-type`): edited in place, never synced.
pub fn local_locations(defaults: &Path, portage_dir: &Path) -> Vec<PathBuf> {
    load(defaults, portage_dir).into_iter().filter(|r| !r.synced).filter_map(|r| r.location.filter(|p| p.is_absolute())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layered_sections_sync_and_local() {
        let d = tempfile::tempdir().unwrap();
        let defaults = d.path().join("defaults.conf");
        std::fs::write(&defaults, "[DEFAULT]\nmain-repo = gentoo\n\n[gentoo]\nlocation = /var/db/repos/gentoo\nsync-type = rsync\nauto-sync = yes\n").unwrap();
        let etc = d.path().join("portage");
        std::fs::create_dir_all(etc.join("repos.conf")).unwrap();
        std::fs::write(etc.join("repos.conf/eselect-repo.conf"), "[guru]\nlocation = /var/db/repos/guru\nsync-type = git\n\n[old]\nlocation = /var/db/repos/old\nsync-type = git\nauto-sync = no\n").unwrap();
        std::fs::write(etc.join("repos.conf/local.conf"), "[mine]\nlocation = /var/db/repos/mine\n").unwrap();
        std::fs::write(etc.join("repos.conf/zz-gentoo.conf"), "[gentoo]\nsync-type = git\n").unwrap();
        assert_eq!(synced_names(&defaults, &etc), vec!["gentoo", "guru"], "auto-sync = no and local excluded");
        assert_eq!(local_locations(&defaults, &etc), vec![PathBuf::from("/var/db/repos/mine")]);
        let g = load(&defaults, &etc).into_iter().find(|r| r.name == "gentoo").unwrap();
        assert_eq!(g.location.as_deref(), Some(Path::new("/var/db/repos/gentoo")), "location kept from the defaults");
        assert!(load(&d.path().join("none"), &d.path().join("none")).is_empty());
    }
}
