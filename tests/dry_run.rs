//! Tests that switch the process-wide `--dry-run` flag. They live in their own test binary (its
//! own process) and run one at a time, so the flag cannot leak into tests running in parallel.
mod common;
use common::*;
use port_cli::commands::{cmd_raw_emerge_with, run_workflow, Ctx, DRY_RUN};
use port_cli::config::Config;
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

static FLAG: Mutex<()> = Mutex::new(());

struct Script(VecDeque<String>);
impl Prompter for Script {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(self.0.pop_front())
    }
    fn say(&mut self, _: &str) {}
}

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().to_path_buf();
    std::fs::create_dir_all(r.join("bin")).unwrap();
    let mut cfg = Config::default();
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.paths.emerge_log = r.join("emerge.log");
    cfg.paths.world_file = r.join("world");
    cfg.output.save_session_logs = false;
    write_script(&r.join("bin"), "emerge", &format!("echo \"$@\" > '{}/args'", r.display()));
    (d, Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 0, no_tui: true })
}

/// Sets the flag for the duration of `f` and always clears it again.
fn dry<T>(f: impl FnOnce() -> T) -> T {
    let _g = FLAG.lock().unwrap_or_else(|e| e.into_inner());
    DRY_RUN.store(true, Ordering::SeqCst);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    DRY_RUN.store(false, Ordering::SeqCst);
    r.unwrap_or_else(|e| std::panic::resume_unwind(e))
}

#[test]
fn raw_emerge_dry_run_prints_and_does_not_run() {
    let (d, ctx) = env();
    let r = dry(|| cmd_raw_emerge_with(&ctx, &["-uDN".to_string(), "@world".to_string()], &mut Script(VecDeque::new())));
    assert_eq!(r.unwrap(), 0);
    assert!(!d.path().join("args").exists());
}

#[test]
fn workflow_dry_run_runs_nothing_and_exits_zero() {
    let (d, ctx) = env();
    let wf = port_cli::workflow::cleanup::depclean(&ctx.cfg);
    let code = dry(|| run_workflow(&ctx, &wf)).unwrap();
    assert_eq!(code, 0);
    assert!(!d.path().join("args").exists(), "dry run must not execute anything");
}

#[test]
fn fetch_dry_run_runs_nothing_and_needs_no_root() {
    let (d, mut ctx) = env();
    ctx.euid = 1000;
    ctx.cfg.paths.vdb = d.path().join("vdb");
    let cli = <port_cli::cli::Cli as clap::Parser>::try_parse_from(["port", "--dry-run", "fetch", "--world"]).unwrap();
    let code = dry(|| port_cli::commands::dispatch(cli, &mut ctx)).unwrap();
    assert_eq!(code, 0);
    assert!(!d.path().join("args").exists());
    let acts = port_cli::workflow::actions::load(&port_cli::workflow::actions::path_in(&d.path().join("state")));
    assert!(acts[0].dry_run);
}
