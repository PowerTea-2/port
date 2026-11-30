mod common;
use common::*;
use port_cli::commands::{cmd_clean, cmd_clean_logs, Ctx};
use port_cli::cli::CleanArgs;
use port_cli::config::Config;
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use port_cli::workflow::clean_report as cr;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Tests that run a fake `emerge` and tests that check "no emerge is running" must not overlap.
static EMERGE: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Script(VecDeque<String>);
impl Prompter for Script {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(self.0.pop_front())
    }
    fn say(&mut self, _: &str) {}
}

fn tree(root: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    fn walk(p: &Path, out: &mut Vec<(PathBuf, u64, std::time::SystemTime)>) {
        let m = std::fs::symlink_metadata(p).unwrap();
        out.push((p.to_path_buf(), m.len(), m.modified().unwrap()));
        if m.is_dir() {
            let mut v: Vec<_> = std::fs::read_dir(p).unwrap().flatten().map(|e| e.path()).collect();
            v.sort();
            for c in v {
                walk(&c, out);
            }
        }
    }
    let mut o = Vec::new();
    walk(root, &mut o);
    o
}

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    for dir in ["distfiles", "binpkgs", "logs/elog", "tmp/dev-libs/foo-1", "etc/portage", "boot", "src/linux-6.6.8-gentoo", "src/linux-6.1.1-gentoo", "bin"] {
        std::fs::create_dir_all(r.join(dir)).unwrap();
    }
    std::fs::write(r.join("distfiles/a.tar.gz"), vec![1u8; 9000]).unwrap();
    std::fs::write(r.join("binpkgs/p.gpkg.tar"), vec![1u8; 5000]).unwrap();
    std::fs::write(r.join("logs/build.log"), "x").unwrap();
    std::fs::write(r.join("logs/emerge-fetch.log"), "keep").unwrap();
    std::fs::write(r.join("logs/elog/e.log"), "x").unwrap();
    std::fs::write(r.join("logs/emerge.log"), "keep").unwrap();
    std::fs::write(r.join("tmp/dev-libs/foo-1/work"), "x").unwrap();
    std::fs::write(r.join("etc/portage/._cfg0000_make.conf"), "x").unwrap();
    std::fs::write(r.join("boot/vmlinuz-6.6.8-gentoo"), "x").unwrap();
    std::fs::write(r.join("boot/vmlinuz-6.1.1-gentoo"), "x").unwrap();
    let mut cfg = Config::default();
    let p = &mut cfg.paths;
    p.distdir = r.join("distfiles");
    p.pkgdir = r.join("binpkgs");
    p.log_dir = r.join("logs");
    p.portage_tmpdir = r.join("tmp");
    p.etc_dir = r.join("etc");
    p.boot_dir = r.join("boot");
    p.src_dir = r.join("src");
    p.preserved_libs_registry = r.join("none");
    cfg.output.save_session_logs = false;
    let ctx = Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 0, no_tui: true };
    (d, ctx)
}

#[test]
fn report_changes_nothing_and_lists_every_tier() {
    let (d, ctx) = env();
    let before = tree(d.path());
    assert_eq!(cmd_clean(&ctx, &CleanArgs { report: true, ..Default::default() }).unwrap(), 0);
    assert_eq!(before, tree(d.path()), "report must not write or delete anything");
    let cats = cr::gather(&ctx.cfg, false, "6.6.8-gentoo");
    let text = cr::render(&cats);
    for needle in ["Distfiles", "Binary packages", "Build logs", "Stale build directories", "Old kernels", "._cfg", "Tier 3"] {
        assert!(text.contains(needle), "{needle}\n{text}");
    }
    assert!(cats.iter().find(|c| c.name == "Distfiles").unwrap().bytes() >= 9000);
}

#[test]
fn running_kernel_is_never_listed_and_tier3_has_no_delete_path() {
    let (d, ctx) = env();
    let old = cr::old_kernels(&ctx.cfg.paths.boot_dir, &ctx.cfg.paths.src_dir, "6.6.8-gentoo");
    let names: Vec<String> = old.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert!(names.contains(&"vmlinuz-6.1.1-gentoo".to_string()) && names.contains(&"linux-6.1.1-gentoo".to_string()), "{names:?}");
    assert!(!names.iter().any(|n| n.contains("6.6.8")), "{names:?}");
    // the report never touches them
    let before = tree(d.path());
    cr::render(&cr::gather(&ctx.cfg, false, "6.6.8-gentoo"));
    assert_eq!(before, tree(d.path()));
    // source scan: only `delete_listed` may remove files in the module, and Tier-3 collectors don't call it
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/workflow/clean_report.rs")).unwrap();
    assert_eq!(src.matches("remove_file").count(), 1);
    assert_eq!(src.matches("remove_dir").count(), 0);
}

#[test]
fn stale_dirs_skipped_while_emerge_runs() {
    let _g = EMERGE.lock().unwrap_or_else(|e| e.into_inner());
    let (_d, ctx) = env();
    assert_eq!(cr::stale_tmp_dirs(&ctx.cfg.paths.portage_tmpdir, false).len(), 1);
    assert!(cr::stale_tmp_dirs(&ctx.cfg.paths.portage_tmpdir, true).is_empty());
}

#[test]
fn logs_listing_precedes_deletion_and_decline_changes_nothing() {
    let _g = EMERGE.lock().unwrap_or_else(|e| e.into_inner());
    let (d, ctx) = env();
    let before = tree(d.path());
    let r = cmd_clean_logs(&ctx, &mut Script(["n".to_string()].into())).unwrap();
    assert_eq!(r, 4);
    assert_eq!(before, tree(d.path()));
    assert_eq!(cmd_clean_logs(&ctx, &mut Script(["y".to_string()].into())).unwrap(), 0);
    assert!(!d.path().join("logs/build.log").exists() && !d.path().join("logs/elog/e.log").exists());
    assert!(d.path().join("logs/emerge.log").exists() && d.path().join("logs/emerge-fetch.log").exists(), "emerge logs are never removed");
    assert!(d.path().join("logs/elog").is_dir());
}

#[test]
fn logs_cleanup_needs_root() {
    let (_d, mut ctx) = env();
    ctx.euid = 1000;
    assert!(cmd_clean_logs(&ctx, &mut Script(VecDeque::new())).unwrap_err().to_string().contains("sudo port clean --logs"));
}

#[test]
fn world_backup_copies_world_and_sets() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("world"), "a/b\n").unwrap();
    std::fs::write(d.path().join("world_sets"), "@s\n").unwrap();
    let b = cr::backup_world(&d.path().join("world"), 1234).unwrap();
    assert_eq!(b.len(), 2);
    assert_eq!(std::fs::read_to_string(&b[0]).unwrap(), "a/b\n");
    assert!(b[0].to_string_lossy().ends_with("world.port-backup.1234"));
    assert!(b[1].to_string_lossy().ends_with("world_sets.port-backup.1234"));
}

#[test]
fn depclean_backs_up_world_before_and_keeps_it_after() {
    let _g = EMERGE.lock().unwrap_or_else(|e| e.into_inner());
    use port_cli::commands::run_workflow;
    let (d, mut ctx) = env();
    std::fs::write(d.path().join("world"), "a/b\n").unwrap();
    ctx.cfg.paths.world_file = d.path().join("world");
    ctx.cfg.behavior.confirm_removals = false;
    write_script(&d.path().join("bin"), "emerge", "case \" $* \" in *\" --pretend \"*) echo 'Number to remove: 1'; exit 0;; esac\nexit 0");
    let _ = run_workflow(&ctx, &port_cli::workflow::cleanup::depclean(&ctx.cfg));
    let backups: Vec<_> = std::fs::read_dir(d.path()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("world.port-backup.")).collect();
    assert_eq!(backups.len(), 1, "exactly one backup expected");
}
