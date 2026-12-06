//! Never re-run `emerge --pretend` for an unchanged state (Phase 1.6). The result is stored under a
//! key made of everything that can change Portage's answer:
//!
//! - the exact arguments, and the environment variables Portage reads for resolution;
//! - the world file and world_sets (what is wanted);
//! - the installed-package database (what is there);
//! - every repository (sync stamps, metadata cache, profiles, git state) and repos.conf;
//! - every ebuild of local repositories (no `sync-type`: edited in place, never synced);
//! - the whole configuration tree under /etc/portage (make.conf, package.*, profile link);
//! - the binary package index (for --usepkg / --getbinpkg).
//!
//! A file's mtime stands in for its contents; any change gives a new key and a fresh calculation.
use crate::config::Config;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// Environment variables that change what emerge resolves.
pub const ENV_VARS: [&str; 8] = ["USE", "ACCEPT_KEYWORDS", "ACCEPT_LICENSE", "EMERGE_DEFAULT_OPTS", "FEATURES", "PORTAGE_CONFIGROOT", "ROOT", "PORTAGE_BINHOST"];

const KEEP: usize = 8;

fn mtime_ns(p: &Path) -> u128 {
    std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())
}

/// Every file and directory under `dir` (recursively, symlinks not followed): path and mtime.
fn hash_tree(h: &mut DefaultHasher, dir: &Path, depth: usize) {
    mtime_ns(dir).hash(h);
    if depth == 0 {
        return;
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    for p in v {
        p.hash(h);
        if p.is_dir() && !p.is_symlink() {
            hash_tree(h, &p, depth - 1);
        } else {
            mtime_ns(&p).hash(h);
            if p.is_symlink() {
                std::fs::read_link(&p).ok().hash(h);
            }
        }
    }
}

fn repo_dirs(cfg: &Config) -> Vec<PathBuf> {
    crate::workflow::autounmask::repo_roots(&cfg.paths.etc_dir.join("portage"), &cfg.paths.repos_dir)
}

/// The state key for `emerge <args>` (hex).
pub fn key(cfg: &Config, args: &[String], env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut h = DefaultHasher::new();
    args.hash(&mut h);
    for v in ENV_VARS {
        (v, env(v)).hash(&mut h);
    }
    for f in [cfg.paths.world_file.clone(), cfg.paths.world_file.with_file_name("world_sets")] {
        std::fs::read(&f).ok().hash(&mut h);
    }
    // installed packages: adding/removing/replacing a package changes its category directory
    hash_tree(&mut h, &cfg.paths.vdb, 1);
    for r in repo_dirs(cfg) {
        r.hash(&mut h);
        for sub in ["", "metadata", "metadata/timestamp.chk", "metadata/timestamp.x", "metadata/timestamp.commit", "metadata/md5-cache", "profiles", ".git/HEAD", ".git/index", ".git/FETCH_HEAD"] {
            mtime_ns(&r.join(sub)).hash(&mut h);
        }
    }
    for r in crate::backend::repos::local_locations(Path::new(crate::backend::repos::DEFAULTS), &cfg.paths.etc_dir.join("portage")) {
        hash_tree(&mut h, &r, 3); // category / package / ebuild
    }
    hash_tree(&mut h, &cfg.paths.etc_dir.join("portage"), 4);
    mtime_ns(&cfg.paths.pkgdir.join("Packages")).hash(&mut h);
    format!("{:016x}", h.finish())
}

pub fn dir(state_dir: &Path) -> PathBuf {
    state_dir.join("pretend-cache")
}

/// A stored result: exit code, when it was calculated, and the output lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub code: i32,
    pub at: u64,
    pub lines: Vec<String>,
}

pub fn load(state_dir: &Path, key: &str) -> Option<Stored> {
    let text = std::fs::read_to_string(dir(state_dir).join(format!("{key}.txt"))).ok()?;
    let mut it = text.lines();
    let code = it.next()?.strip_prefix("code ")?.parse().ok()?;
    let at = it.next()?.strip_prefix("at ")?.parse().ok()?;
    Some(Stored { code, at, lines: it.map(String::from).collect() })
}

/// Stores a result and keeps only the newest few.
pub fn store(state_dir: &Path, key: &str, s: &Stored) {
    let d = dir(state_dir);
    if std::fs::create_dir_all(&d).is_err() {
        return;
    }
    let mut text = format!("code {}\nat {}\n", s.code, s.at);
    for l in &s.lines {
        text.push_str(l);
        text.push('\n');
    }
    let tmp = d.join(format!("{key}.tmp"));
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, d.join(format!("{key}.txt")));
    }
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&d)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "txt"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    entries.sort();
    while entries.len() > KEEP {
        let (_, p) = entries.remove(0);
        let _ = std::fs::remove_file(p);
    }
}

/// True for a step whose result may be reused: emerge with --pretend (read-only), nothing else.
/// Not with --getbinpkg/--getbinpkgonly (-g/-G): a remote binhost index can change at any time.
pub fn cacheable(program: &str, args: &[String]) -> bool {
    let remote = args.iter().any(|a| a.starts_with("--getbinpkg") || (a.starts_with('-') && !a.starts_with("--") && a.contains(['g', 'G'])));
    program == "emerge" && !remote && args.iter().any(|a| a == "--pretend") && crate::scheduler::classify(program, args) == crate::scheduler::Class::Snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(root: &Path) -> Config {
        let mut c = Config::default();
        c.paths.world_file = root.join("world");
        c.paths.vdb = root.join("vdb");
        c.paths.repos_dir = root.join("repos");
        c.paths.etc_dir = root.join("etc");
        c.paths.pkgdir = root.join("binpkgs");
        for d in ["vdb/app-editors/vim-9.1", "repos/gentoo/metadata", "repos/gentoo/profiles", "etc/portage/package.use"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("world"), "app-editors/vim\n").unwrap();
        c
    }

    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }

    #[test]
    fn every_input_changes_the_key_and_nothing_else_does() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let args: Vec<String> = ["--pretend", "@world"].iter().map(|s| s.to_string()).collect();
        let none = |_: &str| None;
        let k = key(&c, &args, &none);
        assert_eq!(key(&c, &args, &none), k, "stable");
        assert_ne!(key(&c, &["--pretend".to_string(), "a/b".to_string()], &none), k, "arguments");
        assert_ne!(key(&c, &args, &|v| (v == "USE").then(|| "-x".to_string())), k, "environment");
        let mut last = k;
        let changes: Vec<Box<dyn Fn()>> = vec![
            Box::new(|| std::fs::write(d.path().join("world"), "app-editors/vim\nx/y\n").unwrap()),
            Box::new(|| std::fs::create_dir_all(d.path().join("vdb/app-editors/nano-8")).unwrap()),
            Box::new(|| std::fs::write(d.path().join("repos/gentoo/metadata/timestamp.chk"), "now").unwrap()),
            Box::new(|| std::fs::write(d.path().join("etc/portage/package.use/mine"), "a/b x\n").unwrap()),
            Box::new(|| std::fs::write(d.path().join("etc/portage/make.conf"), "USE=\"x\"\n").unwrap()),
        ];
        for (i, ch) in changes.iter().enumerate() {
            tick();
            ch();
            let k2 = key(&c, &args, &none);
            assert_ne!(k2, last, "change {i} must give a new key");
            last = k2;
        }
        tick();
        std::fs::write(d.path().join("unrelated"), "x").unwrap();
        assert_eq!(key(&c, &args, &none), last, "unrelated files do not matter");
    }

    #[test]
    fn store_load_and_bounded_size() {
        let d = tempfile::tempdir().unwrap();
        let s = Stored { code: 0, at: 1700000000, lines: vec!["[ebuild   R    ] a/b-1".into(), "".into(), "Total: 1 package".into()] };
        store(d.path(), "abc", &s);
        assert_eq!(load(d.path(), "abc").unwrap(), s);
        assert!(load(d.path(), "nope").is_none());
        for i in 0..20 {
            store(d.path(), &format!("k{i}"), &s);
        }
        assert!(std::fs::read_dir(dir(d.path())).unwrap().count() <= KEEP);
        assert!(cacheable("emerge", &["--pretend".into(), "@world".into()]));
        assert!(!cacheable("emerge", &["--ask".into(), "@world".into()]));
        for remote in ["--getbinpkg", "--getbinpkgonly", "-g", "-uDNg", "-G", "--getbinpkg=y"] {
            assert!(!cacheable("emerge", &["--pretend".into(), remote.into(), "@world".into()]), "{remote}");
        }
        assert!(cacheable("emerge", &["--pretend".into(), "--usepkg".into(), "-uDN".into(), "@world".into()]), "local binpkgs are keyed");
    }

    #[test]
    fn local_overlay_ebuild_edits_change_the_key() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let local = d.path().join("local");
        std::fs::create_dir_all(local.join("app-misc/hello")).unwrap();
        std::fs::write(local.join("app-misc/hello/hello-1.ebuild"), "EAPI=8\n").unwrap();
        std::fs::create_dir_all(d.path().join("etc/portage/repos.conf")).unwrap();
        std::fs::write(
            d.path().join("etc/portage/repos.conf/x.conf"),
            format!("[local]\nlocation = {}\n\n[guru]\nlocation = /var/db/repos/guru\nsync-type = git\n", local.display()),
        )
        .unwrap();
        let args: Vec<String> = vec!["--pretend".into(), "@world".into()];
        let k = key(&c, &args, &|_| None);
        tick();
        std::fs::write(local.join("app-misc/hello/hello-1.ebuild"), "EAPI=8\nIUSE=x\n").unwrap();
        assert_ne!(key(&c, &args, &|_| None), k, "an in-place ebuild edit is seen");
    }
}
