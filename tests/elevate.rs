mod common;
use common::*;
use port_cli::commands::{elevate_queue_with, Ctx};
use port_cli::config::{BinpkgMode, Config};
use port_cli::runner::executor::Executor;
use port_cli::ui::menu::MenuItem;
use std::path::PathBuf;

fn env(euid: u32) -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    let exec = Executor::with_path(d.path().join("bin"));
    (d, Ctx { cfg: Config::default(), exec, euid, no_tui: false })
}

#[test]
fn queue_is_rerun_through_sudo_with_the_same_items_and_policy() {
    let (d, ctx) = env(1000);
    write_script(&d.path().join("bin"), "sudo", &format!("echo \"$@\" > '{}/sudo.args'; exit 0", d.path().display()));
    let sudo = d.path().join("bin/sudo");
    let r = elevate_queue_with(&ctx, &[MenuItem::Update, MenuItem::Search], BinpkgMode::Remote, &|n| (n == "sudo").then(|| sudo.clone()), &|_| true);
    assert_eq!(r, Some(0));
    let args = std::fs::read_to_string(d.path().join("sudo.args")).unwrap();
    assert!(args.starts_with("-- "), "{args}");
    assert!(args.contains(" queue update,search --binpkg remote"), "{args}");
}

#[test]
fn sudo_failure_is_reported_and_the_dashboard_survives() {
    let (d, ctx) = env(1000);
    write_script(&d.path().join("bin"), "sudo", "exit 1");
    let sudo = d.path().join("bin/sudo");
    assert_eq!(elevate_queue_with(&ctx, &[MenuItem::Update], BinpkgMode::default(), &|_| Some(sudo.clone()), &|_| true), Some(1));
}

#[test]
fn nothing_is_spawned_for_root_or_untrusted_binaries_or_missing_tools() {
    let (d, ctx) = env(0);
    write_script(&d.path().join("bin"), "sudo", &format!("echo ran > '{}/ran'", d.path().display()));
    let sudo = d.path().join("bin/sudo");
    let f = |_: &str| Some(sudo.clone());
    assert_eq!(elevate_queue_with(&ctx, &[MenuItem::Update], BinpkgMode::default(), &f, &|_| true), None, "root never elevates");
    let (d2, ctx2) = env(1000);
    write_script(&d2.path().join("bin"), "sudo", &format!("echo ran > '{}/ran'", d2.path().display()));
    let sudo2: PathBuf = d2.path().join("bin/sudo");
    assert_eq!(elevate_queue_with(&ctx2, &[MenuItem::Update], BinpkgMode::default(), &|_| Some(sudo2.clone()), &|_| false), None, "untrusted binary");
    assert_eq!(elevate_queue_with(&ctx2, &[MenuItem::Update], BinpkgMode::default(), &|_| None, &|_| true), None, "no sudo");
    assert!(!d.path().join("ran").exists() && !d2.path().join("ran").exists());
}

#[test]
fn queue_subcommand_refuses_root_actions_without_root() {
    use clap::Parser;
    use port_cli::commands::dispatch;
    let (_d, mut ctx) = env(1000);
    let cli = port_cli::cli::Cli::try_parse_from(["port", "queue", "update"]).unwrap();
    let e = dispatch(cli, &mut ctx).unwrap_err().to_string();
    assert!(e.contains("sudo port queue update"), "{e}");
    let bad = port_cli::cli::Cli::try_parse_from(["port", "queue", "frobnicate"]).unwrap();
    assert!(dispatch(bad, &mut ctx).is_err());
}

#[test]
fn queue_is_hidden_from_help_and_elevation_can_be_switched_off() {
    use clap::CommandFactory;
    let help = port_cli::cli::Cli::command().render_long_help().to_string();
    assert!(!help.contains("queue"), "internal command must not be advertised");
    let c = Config::parse("[behavior]\nelevation = \"none\"\n").unwrap();
    assert_eq!(c.behavior.elevation, port_cli::config::Elevation::None);
    assert!(Config::parse("[behavior]\nelevation = \"su\"\n").is_err());
}
