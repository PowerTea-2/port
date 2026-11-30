mod common;
use common::*;
use port_cli::commands::{cmd_raw_emerge_with, Ctx};
use port_cli::config::Config;
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use std::collections::VecDeque;

struct Script(VecDeque<String>);
impl Prompter for Script {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(self.0.pop_front())
    }
    fn say(&mut self, _: &str) {}
}

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    write_script(&d.path().join("bin"), "emerge", &format!("echo \"$@\" > '{}/args'", d.path().display()));
    let exec = Executor::with_path(d.path().join("bin"));
    (d, Ctx { cfg: Config::default(), exec, euid: 0, no_tui: true })
}

fn args(d: &tempfile::TempDir) -> String {
    std::fs::read_to_string(d.path().join("args")).unwrap_or_default().trim().to_string()
}

fn v(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

#[test]
fn mutating_raw_emerge_gets_ask_and_keeps_the_users_arguments() {
    let (d, ctx) = env();
    assert_eq!(cmd_raw_emerge_with(&ctx, &v("-uDN @world"), &mut Script(VecDeque::new())).unwrap(), 0);
    assert_eq!(args(&d), "--ask -uDN @world");
    cmd_raw_emerge_with(&ctx, &v("--info"), &mut Script(VecDeque::new())).unwrap();
    assert_eq!(args(&d), "--info");
}

#[test]
fn auto_ask_can_be_switched_off() {
    let (d, mut ctx) = env();
    ctx.cfg.behavior.auto_ask = false;
    cmd_raw_emerge_with(&ctx, &v("-uDN @world"), &mut Script(VecDeque::new())).unwrap();
    assert_eq!(args(&d), "-uDN @world");
}

#[test]
fn critical_unmerge_is_refused_without_a_typed_yes() {
    let (d, ctx) = env();
    assert_eq!(cmd_raw_emerge_with(&ctx, &v("-C sys-libs/glibc"), &mut Script(["y".to_string()].into())).unwrap(), 4);
    assert_eq!(args(&d), "", "emerge must not have run");
    assert_eq!(cmd_raw_emerge_with(&ctx, &v("-C sys-libs/glibc"), &mut Script(VecDeque::new())).unwrap(), 4, "no answer = no");
    assert_eq!(cmd_raw_emerge_with(&ctx, &v("-C sys-libs/glibc"), &mut Script(["yes".to_string()].into())).unwrap(), 0);
    assert!(args(&d).contains("--ask") && args(&d).contains("sys-libs/glibc"));
}

#[test]
fn dry_run_prints_and_does_not_run() {
    use port_cli::commands::DRY_RUN;
    use std::sync::atomic::Ordering;
    let (d, ctx) = env();
    DRY_RUN.store(true, Ordering::SeqCst);
    let r = cmd_raw_emerge_with(&ctx, &v("-uDN @world"), &mut Script(VecDeque::new()));
    DRY_RUN.store(false, Ordering::SeqCst);
    assert_eq!(r.unwrap(), 0);
    assert_eq!(args(&d), "");
}

#[test]
fn update_flag_options() {
    use port_cli::backend::emerge::world_update;
    use port_cli::config::{BinpkgMode, UpdateConfig};
    let mut c = UpdateConfig::default();
    let base = world_update(&c, false, false, true, BinpkgMode::default());
    assert!(base.contains(&"--newuse".to_string()) && !base.contains(&"--keep-going".to_string()));
    c.changed_use = true;
    c.keep_going = true;
    c.backtrack = Some(30);
    let a = world_update(&c, false, false, true, BinpkgMode::default());
    assert!(a.contains(&"--changed-use".to_string()) && !a.contains(&"--newuse".to_string()));
    assert!(a.contains(&"--keep-going".to_string()) && a.contains(&"--backtrack=30".to_string()));
}
