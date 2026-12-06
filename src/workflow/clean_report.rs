//! `port clean --report` (Tier 0, strictly read-only) and the exact target lists for Tier 1 actions.
//! Sizes are allocated blocks (`st_blocks * 512`), never `st_size`. Sizes are computed only here
//! (the report), never at startup or by `port check`. This module contains no code that deletes or
//! edits anything except `delete_listed`, which removes only files a caller listed and the user
//! confirmed; Tier 3 items are report-only by construction (no delete path reaches them).
use crate::config::Config;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tier {
    /// Regenerable disk junk: removal needs a listed, confirmed action.
    T1,
    /// Portage state / package removal: previewed by Portage tools first.
    T2,
    /// Report only; `port` never edits or deletes these.
    T3,
}

#[derive(Debug, Clone)]
pub struct Category {
    pub tier: Tier,
    pub name: &'static str,
    pub items: Vec<Item>,
    /// How the user cleans it (command or external tool).
    pub action: String,
    pub note: Option<String>,
}

impl Category {
    pub fn bytes(&self) -> u64 {
        self.items.iter().map(|i| i.bytes).sum()
    }
}

/// Allocated bytes of a file or tree. Symlinks are not followed.
pub fn allocated_bytes(p: &Path) -> u64 {
    let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
    let mut total = m.blocks() * 512;
    if m.is_dir() {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                total += allocated_bytes(&e.path());
            }
        }
    }
    total
}

pub fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

/// True when any process is named `emerge` (stale-dir cleanup must not run then).
pub fn emerge_active() -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else { return false };
    rd.flatten().any(|e| {
        e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())
            && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "emerge")
    })
}

fn children(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn items_of(paths: Vec<PathBuf>) -> Vec<Item> {
    paths.into_iter().map(|p| Item { bytes: allocated_bytes(&p), path: p }).collect()
}

/// Regular `*.log` files directly in the log dir and in `elog/` (never directories, never emerge.log).
pub fn log_files(log_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for d in [log_dir.to_path_buf(), log_dir.join("elog")] {
        for p in children(&d) {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let regular = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file());
            if regular && (name.ends_with(".log") || name.ends_with(".log.gz")) && name != "emerge.log" && name != "emerge-fetch.log" {
                out.push(p);
            }
        }
    }
    out
}

/// Per-package work dirs (`cat/pkg-ver`) left in PORTAGE_TMPDIR. Empty when emerge is running.
pub fn stale_tmp_dirs(tmp: &Path, emerge_running: bool) -> Vec<PathBuf> {
    if emerge_running {
        return Vec::new();
    }
    let mut out = Vec::new();
    for cat in children(tmp) {
        if cat.file_name().map_or(true, |n| n == "portage" || n.to_string_lossy().starts_with('.')) || !cat.is_dir() {
            continue;
        }
        out.extend(children(&cat).into_iter().filter(|p| p.is_dir()));
    }
    out
}

/// `._cfg0000_name` files under `etc` (bounded depth); dispatch-conf resolves them.
pub fn pending_cfg_files(etc: &Path, depth: u8) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if depth == 0 {
        return out;
    }
    for p in children(etc) {
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if m.is_dir() {
            out.extend(pending_cfg_files(&p, depth - 1));
        } else if name.starts_with("._cfg") {
            out.push(p);
        }
    }
    out
}

pub fn running_kernel() -> String {
    // SAFETY: uname fills the struct we own.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return String::new();
    }
    let bytes: Vec<u8> = u.release.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Kernel files/dirs for versions other than the running one. The running kernel is never listed.
pub fn old_kernels(boot: &Path, src: &Path, running_release: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in children(boot) {
        let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(v) = n.strip_prefix("vmlinuz-").or_else(|| n.strip_prefix("kernel-")).or_else(|| n.strip_prefix("initramfs-")) {
            let v = v.trim_end_matches(".img");
            if !running_release.is_empty() && v != running_release {
                out.push(p);
            }
        }
    }
    for p in children(src) {
        let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(v) = n.strip_prefix("linux-") {
            // /usr/src/linux-6.6.8-gentoo corresponds to release 6.6.8-gentoo
            if !running_release.is_empty() && v != running_release && p.is_dir() {
                out.push(p);
            }
        }
    }
    out
}

pub fn gather(cfg: &Config, emerge_running: bool, running_release: &str) -> Vec<Category> {
    let p = &cfg.paths;
    let registry = std::fs::read_to_string(&p.preserved_libs_registry).map(|t| t.len()).unwrap_or(0);
    let v = vec![
        Category { tier: Tier::T1, name: "Distfiles", items: items_of(children(&p.distdir)), action: "sudo port clean --distfiles".into(), note: Some("eclean-dist --deep can remove distfiles needed for offline rebuilds".into()) },
        Category { tier: Tier::T1, name: "Binary packages", items: items_of(children(&p.pkgdir)), action: "sudo port clean --binpkgs".into(), note: Some("eclean-pkg can remove binpkgs you keep for rollbacks".into()) },
        Category { tier: Tier::T1, name: "Build logs and elogs", items: items_of(log_files(&p.log_dir)), action: "sudo port clean --logs".into(), note: None },
        Category {
            tier: Tier::T1,
            name: "Stale build directories",
            items: items_of(stale_tmp_dirs(&p.portage_tmpdir, emerge_running)),
            action: "remove manually after checking no emerge runs".into(),
            note: emerge_running.then(|| "skipped: emerge is running".to_string()),
        },
        Category {
            tier: Tier::T2,
            name: "Preserved libraries",
            items: if registry > 2 { vec![Item { path: p.preserved_libs_registry.clone(), bytes: 0 }] } else { Vec::new() },
            action: "sudo port clean --preserved".into(),
            note: None,
        },
        Category { tier: Tier::T2, name: "Unneeded dependencies", items: Vec::new(), action: "sudo port clean   (always previewed with --pretend first)".into(), note: Some("count shown by the preview, not by the report".into()) },
        Category { tier: Tier::T3, name: "Pending config updates (._cfg*)", items: items_of(pending_cfg_files(&p.etc_dir, 4)), action: "review with `port etc` (diffs), merge with `sudo port etc` (dispatch-conf)".into(), note: None },
        Category { tier: Tier::T3, name: "Old kernels", items: items_of(old_kernels(&p.boot_dir, &p.src_dir, running_release)), action: "use eclean-kernel yourself; the running kernel is never listed".into(), note: None },
        Category { tier: Tier::T3, name: "Obsolete package.* entries", items: Vec::new(), action: "run eix-test-obsolete".into(), note: Some("not scanned by port".into()) },
        Category { tier: Tier::T3, name: "Unowned files", items: Vec::new(), action: "use qfile/equery belongs yourself".into(), note: Some("not scanned by port".into()) },
    ];
    v
}

pub fn render(cats: &[Category]) -> String {
    let mut s = String::from("Portage cleanliness report (read-only; nothing was changed)\n");
    for (tier, title) in [(Tier::T1, "Tier 1: regenerable disk junk"), (Tier::T2, "Tier 2: package state"), (Tier::T3, "Tier 3: report only (port never edits or deletes these)")] {
        s.push_str(&format!("\n{title}\n"));
        for c in cats.iter().filter(|c| c.tier == tier) {
            s.push_str(&format!("  {:<34} {:>5} item(s) {:>10}   -> {}\n", c.name, c.items.len(), human(c.bytes()), c.action));
            if let Some(n) = &c.note {
                s.push_str(&format!("      note: {n}\n"));
            }
        }
    }
    s
}

/// Removes exactly the listed regular files (never directories). Callers show the list and confirm first.
pub fn delete_listed(files: &[PathBuf]) -> (usize, Vec<String>) {
    let (mut ok, mut errs) = (0, Vec::new());
    for f in files {
        match std::fs::symlink_metadata(f) {
            Ok(m) if m.is_file() => match std::fs::remove_file(f) {
                Ok(()) => ok += 1,
                Err(e) => errs.push(format!("{}: {e}", f.display())),
            },
            _ => errs.push(format!("{}: not a regular file, skipped", f.display())),
        }
    }
    (ok, errs)
}

/// Copies the world file (and `world_sets` next to it) before depclean. Returns the backup paths.
pub fn backup_world(world: &Path, timestamp: u64) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut targets = vec![world.to_path_buf()];
    if let Some(dir) = world.parent() {
        let sets = dir.join("world_sets");
        if sets.is_file() {
            targets.push(sets);
        }
    }
    for t in targets {
        let name = t.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let dst = t.with_file_name(format!("{name}.port-backup.{timestamp}"));
        std::fs::copy(&t, &dst)?;
        out.push(dst);
    }
    Ok(out)
}
