mod common;
use common::*;
use port_cli::commands::{run_workflow, Ctx};
use port_cli::config::{BinpkgMode, Config};
use port_cli::notify;
use port_cli::runner::executor::Executor;
use port_cli::workflow::install;

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().to_path_buf();
    std::fs::create_dir_all(r.join("bin")).unwrap();
    write_script(&r.join("bin"), "emerge", "exit 0");
    let mut cfg = Config::default();
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.paths.emerge_log = r.join("emerge.log");
    cfg.output.save_session_logs = false;
    (d, Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 0, no_tui: true })
}

#[test]
fn notify_send_receives_a_sanitized_message_and_the_users_bus() {
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "notify-send", &format!("echo \"$@\" > '{0}/n.args'; echo \"$DBUS_SESSION_BUS_ADDRESS $XDG_RUNTIME_DIR\" > '{0}/n.env'", d.path().display()));
    let (s, b) = notify::message("Update", true, 900);
    // Target the current uid: switching to another uid needs root, and the suite also runs as a user.
    let me = unsafe { libc::geteuid() };
    assert!(notify::send(&ctx.exec, Some(me), &s, &b));
    let a = std::fs::read_to_string(d.path().join("n.args")).unwrap();
    assert!(a.contains("--app-name=port") && a.contains("Update finished after 15m"), "{a}");
    let e = std::fs::read_to_string(d.path().join("n.env")).unwrap();
    assert!(e.contains(&format!("unix:path=/run/user/{me}/bus")), "{e}");
    // missing notify-send is a quiet false, not an error
    std::fs::remove_file(d.path().join("bin/notify-send")).unwrap();
    assert!(!notify::send(&ctx.exec, None, "a", "b"));
}

#[test]
fn milestone_fires_once_when_the_hundredth_package_completes() {
    let (d, ctx) = env();
    std::fs::create_dir_all(d.path().join("state")).unwrap();
    std::fs::write(d.path().join("state/merged.count"), "98").unwrap();
    // the fake emerge logs three completed merges while it runs, as Portage does
    write_script(&d.path().join("bin"), "emerge", &format!("for i in 1 2 3; do echo \"$(/bin/date +%s):  ::: completed emerge ($i of 3) a/p$i-1 to /\" >> '{}'; done", ctx.cfg.paths.emerge_log.display()));
    let wf = install::build(&["a/b".to_string()], &ctx.cfg, false, BinpkgMode::default());
    assert_eq!(run_workflow(&ctx, &wf).unwrap(), 0);
    // 98 + 3 = 101 crosses 100; a later run adds nothing without new completions
    assert_eq!(std::fs::read_to_string(d.path().join("state/merged.count")).unwrap(), "101");
    run_workflow(&ctx, &wf).unwrap();
    assert_eq!(std::fs::read_to_string(d.path().join("state/merged.count")).unwrap(), "104", "each run counts only its own completions");
}
