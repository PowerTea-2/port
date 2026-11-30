mod common;
use common::*;
use port_cli::commands::Ctx;
use port_cli::config::Config;
use port_cli::extras::{cmd_config_check, cmd_edit, cmd_security, doctor, resolve_edit_target};
use port_cli::runner::executor::Executor;
use port_cli::workflow::check::Level;
use std::os::unix::fs::symlink;

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().to_path_buf();
    std::fs::create_dir_all(r.join("etc/portage/package.use")).unwrap();
    std::fs::create_dir_all(r.join("bin")).unwrap();
    std::fs::write(r.join("etc/portage/make.conf"), "CFLAGS=\"-O2\"\n").unwrap();
    let mut cfg = Config::default();
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.run_dir = r.join("run");
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.paths.emerge_log = r.join("emerge.log");
    (d, Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 0, no_tui: true })
}

#[test]
fn edit_stays_inside_etc_portage_and_refuses_escapes() {
    let (d, ctx) = env();
    let etc = &ctx.cfg.paths.etc_dir;
    assert!(resolve_edit_target(etc, "make.conf").unwrap().ends_with("portage/make.conf"));
    assert!(resolve_edit_target(etc, "package.use/new").unwrap().ends_with("package.use/new"));
    assert!(resolve_edit_target(etc, &format!("{}/portage/make.conf", etc.display())).is_ok());
    assert!(resolve_edit_target(etc, "../passwd").is_err());
    assert!(resolve_edit_target(etc, "/etc/shadow").is_err());
    // external symlink is refused; internal symlink is fine
    std::fs::write(d.path().join("outside"), "x").unwrap();
    symlink(d.path().join("outside"), etc.join("portage/evil")).unwrap();
    assert!(resolve_edit_target(etc, "evil").unwrap_err().to_string().contains("outside"));
    symlink(etc.join("portage/make.conf"), etc.join("portage/alias")).unwrap();
    assert!(resolve_edit_target(etc, "alias").is_ok());
    // new file whose parent is a symlink out of the tree
    symlink(d.path(), etc.join("portage/dir")).unwrap();
    assert!(resolve_edit_target(etc, "dir/new").is_err());
    // pending cfg files go to dispatch-conf
    assert!(resolve_edit_target(etc, "._cfg0000_make.conf").unwrap_err().to_string().contains("dispatch-conf"));
}

#[test]
fn edit_runs_the_editor_on_the_resolved_file_and_takes_a_lock() {
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "nano", &format!("echo \"$@\" > '{}/edited'", d.path().display()));
    std::env::remove_var("SUDO_EDITOR");
    std::env::remove_var("EDITOR");
    std::env::remove_var("VISUAL");
    assert_eq!(cmd_edit(&ctx, "make.conf").unwrap(), 0);
    let got = std::fs::read_to_string(d.path().join("edited")).unwrap();
    assert!(got.trim().ends_with("portage/make.conf"), "{got}");
    assert!(d.path().join("run/edit.lock").exists());
}

#[test]
fn second_edit_is_refused_while_the_lock_is_held() {
    use std::os::unix::io::AsRawFd;
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "nano", "exit 0");
    std::fs::create_dir_all(d.path().join("run")).unwrap();
    let held = std::fs::OpenOptions::new().create(true).append(true).open(d.path().join("run/edit.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    assert!(cmd_edit(&ctx, "make.conf").unwrap_err().to_string().contains("already running"));
}

#[test]
fn edit_needs_root_with_the_exact_command() {
    let (_d, mut ctx) = env();
    ctx.euid = 1000;
    assert!(cmd_edit(&ctx, "make.conf").unwrap_err().to_string().contains("sudo port edit make.conf"));
}

#[test]
fn security_lists_and_exit_code_reflects_findings() {
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "glsa-check", &format!("echo \"$@\" > '{}/glsa.args'\necho '202401-01 [N] foo ( 1.0 )'", d.path().display()));
    assert_eq!(cmd_security(&ctx).unwrap(), 1);
    let a = std::fs::read_to_string(d.path().join("glsa.args")).unwrap();
    assert_eq!(a.trim(), "--list affected", "read-only invocation only");
    write_script(&d.path().join("bin"), "glsa-check", "exit 0");
    assert_eq!(cmd_security(&ctx).unwrap(), 0);
}

#[test]
fn doctor_reports_without_crashing_when_everything_is_missing() {
    let (_d, ctx) = env();
    let f = doctor(&ctx.cfg, &ctx.exec, 1000, "loaded and valid");
    assert!(f.iter().any(|x| x.name == "Portage" && x.level == Level::Fail));
    assert!(f.iter().any(|x| x.name == "emerge.log" && x.level == Level::Warn));
    assert!(f.iter().any(|x| x.name == "Privileges" && x.detail.contains("unprivileged")));
}

#[test]
fn config_check_validates_offline() {
    let d = tempfile::tempdir().unwrap();
    let good = d.path().join("good.toml");
    std::fs::write(&good, "[ui]\ntheme = \"gentoo\"\n").unwrap();
    assert_eq!(cmd_config_check(Some(&good)).unwrap(), 0);
    let bad = d.path().join("bad.toml");
    std::fs::write(&bad, "[ui]\nthem = \"x\"\n").unwrap();
    assert!(cmd_config_check(Some(&bad)).is_err());
    assert!(cmd_config_check(Some(&d.path().join("missing.toml"))).is_err());
}

#[test]
fn dry_run_runs_nothing_and_exits_zero() {
    use port_cli::commands::{run_workflow, DRY_RUN};
    use std::sync::atomic::Ordering;
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "emerge", &format!("echo ran > '{}/ran'", d.path().display()));
    let wf = port_cli::workflow::cleanup::depclean(&ctx.cfg);
    DRY_RUN.store(true, Ordering::SeqCst);
    let code = run_workflow(&ctx, &wf).unwrap();
    DRY_RUN.store(false, Ordering::SeqCst);
    assert_eq!(code, 0);
    assert!(!d.path().join("ran").exists(), "dry run must not execute anything");
}

#[test]
fn post_update_checklist_lists_only_checked_facts() {
    use port_cli::commands::post_update_checklist;
    let (d, mut ctx) = env();
    ctx.cfg.paths.src_dir = d.path().join("src");
    ctx.cfg.paths.preserved_libs_registry = d.path().join("none");
    std::fs::write(ctx.cfg.paths.etc_dir.join("._cfg0000_x"), "x").unwrap();
    write_script(&d.path().join("bin"), "eselect", "echo 2");
    let out = post_update_checklist(&ctx).join("\n");
    assert!(out.contains("2 unread") && out.contains("Config updates"), "{out}");
    assert!(!out.contains("Security advisories"), "glsa-check missing => not claimed: {out}");
    std::fs::remove_file(ctx.cfg.paths.etc_dir.join("._cfg0000_x")).unwrap();
    write_script(&d.path().join("bin"), "eselect", "echo 0");
    assert!(post_update_checklist(&ctx).join("\n").contains("nothing needs attention"));
}
