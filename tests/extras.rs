mod common;
use common::*;
use port_cli::commands::Ctx;
use port_cli::config::Config;
use port_cli::extras::{cmd_config_check, cmd_edit_with, cmd_security, doctor, resolve_edit_target};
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
    assert_eq!(cmd_edit_with(&ctx, "make.conf", None, &mut answers(&[])).unwrap(), 0);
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
    assert!(cmd_edit_with(&ctx, "make.conf", None, &mut answers(&[])).unwrap_err().to_string().contains("already running"));
}

#[test]
fn edit_needs_root_with_the_exact_command() {
    let (_d, mut ctx) = env();
    ctx.euid = 1000;
    assert!(cmd_edit_with(&ctx, "make.conf", None, &mut answers(&[])).unwrap_err().to_string().contains("sudo port edit make.conf"));
}

/// The sudo user for the sudoedit-style tests: `nobody` when the tests run as root (a real
/// privilege drop), else the current user (setuid to yourself needs no privilege).
fn sudo_env() -> (tempfile::TempDir, Ctx, u32) {
    use std::os::unix::fs::PermissionsExt;
    let (d, ctx) = env();
    let me = unsafe { libc::geteuid() };
    let uid = if me == 0 { 65534 } else { me };
    for p in [d.path().to_path_buf(), d.path().join("bin")] {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let bin = d.path().join("bin");
    write_script(&bin, "cat", "exec /bin/cat \"$@\"");
    write_script(&bin, "diff", "exec /usr/bin/diff \"$@\"");
    write_script(&bin, "id", "exec /usr/bin/id \"$@\"");
    for k in ["SUDO_EDITOR", "EDITOR", "VISUAL"] {
        std::env::remove_var(k);
    }
    (d, ctx, uid)
}

#[test]
fn edit_under_sudo_runs_the_editor_as_the_user_and_writes_back_after_yes() {
    use std::os::unix::fs::PermissionsExt;
    let (d, ctx, uid) = sudo_env();
    let conf = ctx.cfg.paths.etc_dir.join("portage/make.conf");
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o640)).unwrap();
    // the "editor" appends the uid it runs as to the file it was given
    write_script(&d.path().join("bin"), "nano", "/usr/bin/id -u >> \"$1\"");
    let mut p = answers(&["y"]);
    assert_eq!(cmd_edit_with(&ctx, "make.conf", Some(uid), &mut p).unwrap(), 0);
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), format!("CFLAGS=\"-O2\"\n{uid}\n"), "edited as uid {uid}");
    assert_eq!(std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777, 0o640, "mode kept");
    assert!(p.1.iter().any(|q| q.contains("Write these changes")), "{:?}", p.1);
}

#[test]
fn edit_under_sudo_changes_nothing_on_no_unchanged_or_editor_failure() {
    let (d, ctx, uid) = sudo_env();
    let conf = ctx.cfg.paths.etc_dir.join("portage/make.conf");
    let bin = d.path().join("bin");
    write_script(&bin, "nano", "echo 'USE=\"x\"' >> \"$1\"");
    assert_eq!(cmd_edit_with(&ctx, "make.conf", Some(uid), &mut answers(&["n"])).unwrap(), 4, "declined");
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "CFLAGS=\"-O2\"\n");
    write_script(&bin, "nano", "exit 0");
    let mut p = answers(&[]);
    assert_eq!(cmd_edit_with(&ctx, "make.conf", Some(uid), &mut p).unwrap(), 0, "unchanged");
    assert!(p.1.is_empty(), "nothing to confirm: {:?}", p.1);
    write_script(&bin, "nano", "echo junk >> \"$1\"; exit 3");
    assert_eq!(cmd_edit_with(&ctx, "make.conf", Some(uid), &mut answers(&["y"])).unwrap(), 3, "editor failed");
    assert_eq!(std::fs::read_to_string(&conf).unwrap(), "CFLAGS=\"-O2\"\n");
}

#[test]
fn edit_under_sudo_can_create_a_new_file() {
    let (d, ctx, uid) = sudo_env();
    write_script(&d.path().join("bin"), "nano", "echo 'app-editors/vim minimal' > \"$1\"");
    assert_eq!(cmd_edit_with(&ctx, "package.use/vim", Some(uid), &mut answers(&["yes"])).unwrap(), 0);
    assert_eq!(std::fs::read_to_string(ctx.cfg.paths.etc_dir.join("portage/package.use/vim")).unwrap(), "app-editors/vim minimal\n");
}

#[test]
fn restricted_sudo_policy_refuses_edit_and_raw_emerge_under_sudo() {
    use port_cli::config::SudoPolicy;
    let (d, mut ctx, uid) = sudo_env();
    ctx.cfg.security.sudo = SudoPolicy::Restricted;
    write_script(&d.path().join("bin"), "nano", "exit 0");
    let e = cmd_edit_with(&ctx, "make.conf", Some(uid), &mut answers(&[])).unwrap_err().to_string();
    assert!(e.contains("restricted"), "{e}");
    assert_eq!(cmd_edit_with(&ctx, "make.conf", None, &mut answers(&[])).unwrap(), 0, "a real root login is not sudo");
    assert!(ctx.cfg.security.refuses_under_sudo(0, true));
}

#[test]
fn security_lists_and_exit_code_reflects_findings() {
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "glsa-check", &format!("echo \"$@\" > '{}/glsa.args'\necho '202401-01 [N] foo ( 1.0 )'", d.path().display()));
    assert_eq!(cmd_security(&ctx, false).unwrap(), 1);
    let a = std::fs::read_to_string(d.path().join("glsa.args")).unwrap();
    assert_eq!(a.trim(), "--list affected", "read-only invocation only");
    write_script(&d.path().join("bin"), "glsa-check", "exit 0");
    assert_eq!(cmd_security(&ctx, false).unwrap(), 0);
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

#[test]
fn etc_shows_pending_updates_and_runs_dispatch_conf_only_after_yes() {
    use port_cli::extras::{cfg_original, cmd_etc};
    let (d, mut ctx) = env();
    let bin = d.path().join("bin");
    write_script(&bin, "diff", "exec /usr/bin/diff \"$@\"");
    write_script(&bin, "dispatch-conf", &format!("echo ran > '{}/dispatched'", d.path().display()));
    let etc = ctx.cfg.paths.etc_dir.clone();
    assert_eq!(cfg_original(&etc.join("portage/._cfg0001_make.conf")), Some(etc.join("portage/make.conf")));
    assert_eq!(cfg_original(&etc.join("portage/._cfgxx_make.conf")), None);
    assert_eq!(cmd_etc(&ctx, &mut answers(&[])).unwrap(), 0, "nothing pending");
    std::fs::write(etc.join("portage/._cfg0000_make.conf"), "CFLAGS=\"-O2 -pipe\"\n").unwrap();
    std::fs::write(etc.join("._cfg0000_fstab"), "new\n").unwrap();
    ctx.euid = 1000;
    let mut p = answers(&["y"]);
    assert_eq!(cmd_etc(&ctx, &mut p).unwrap(), 0);
    assert!(p.1.is_empty() && !d.path().join("dispatched").exists(), "not root: list only");
    ctx.euid = 0;
    assert_eq!(cmd_etc(&ctx, &mut answers(&["n"])).unwrap(), 4);
    assert!(!d.path().join("dispatched").exists());
    assert_eq!(cmd_etc(&ctx, &mut answers(&["y"])).unwrap(), 0);
    assert!(d.path().join("dispatched").exists());
}
