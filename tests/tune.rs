mod common;
use common::*;
use port_cli::cli::TuneArgs;
use port_cli::commands::{cmd_tune, run_workflow, Ctx};
use port_cli::config::{BinpkgMode, Config};
use port_cli::runner::executor::Executor;
use port_cli::tune::{self, Peaks, RunRecord, Sampler};
use port_cli::workflow::install;
use std::time::{Duration, Instant};

fn env(collect: bool) -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().to_path_buf();
    std::fs::create_dir_all(r.join("bin")).unwrap();
    write_script(&r.join("bin"), "emerge", "exit 0");
    write_script(&r.join("bin"), "portageq", "echo 'MAKEOPTS=\"-j8\"'\necho 'EMERGE_DEFAULT_OPTS=\"--jobs=2 --load-average=9\"'\necho 'PORTAGE_NICENESS=\"3\"'");
    let mut cfg = Config::default();
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.paths.emerge_log = r.join("emerge.log");
    cfg.tuning.collect = collect;
    cfg.output.save_session_logs = false;
    cfg.behavior.confirm_removals = false;
    (d, Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 0, no_tui: true })
}

fn merge(ctx: &Ctx) {
    let wf = install::build(&["a/b".to_string()], &ctx.cfg, false, BinpkgMode::default());
    let _ = run_workflow(ctx, &wf);
}

#[test]
fn collection_is_off_by_default_and_writes_nothing() {
    let (d, ctx) = env(false);
    merge(&ctx);
    assert!(!d.path().join("state/tuning.jsonl").exists());
    assert!(!d.path().join("state").exists() || std::fs::read_dir(d.path().join("state")).unwrap().all(|e| e.unwrap().file_name() != "tuning.jsonl"));
}

#[test]
fn enabled_collection_records_one_run_with_active_settings() {
    let (d, ctx) = env(true);
    std::fs::write(&ctx.cfg.paths.emerge_log, "").unwrap();
    merge(&ctx);
    let runs = tune::load_runs(&d.path().join("state/tuning.jsonl"));
    assert_eq!(runs.len(), 1);
    let r = &runs[0];
    assert_eq!((r.exit, r.makeopts.as_str(), r.jobs, r.load_limit, r.niceness), (0, "-j8", Some(2), Some(9.0), Some(3)));
    assert!(r.cpus >= 1);
    assert!(r.peaks.samples >= 1, "sampler ran at least once");
}

#[test]
fn pretend_and_depclean_are_never_sampled() {
    let (d, ctx) = env(true);
    let wf = install::build(&["a/b".to_string()], &ctx.cfg, true, BinpkgMode::default());
    let _ = run_workflow(&ctx, &wf);
    assert!(!d.path().join("state/tuning.jsonl").exists());
}

#[test]
fn advisor_never_modifies_any_config_file() {
    let (d, ctx) = env(true);
    std::fs::create_dir_all(d.path().join("etc/portage")).unwrap();
    let mk = d.path().join("etc/portage/make.conf");
    std::fs::write(&mk, "MAKEOPTS=\"-j12\"\n").unwrap();
    for i in 0..8 {
        tune::append_run(&d.path().join("state/tuning.jsonl"), &RunRecord { ts: i, cpus: 8, ram_kb: 8 * 1024 * 1024, jobs: Some(8), peaks: Peaks { max_swap_used_kb: Some(1000), ..Default::default() }, ..Default::default() }).unwrap();
    }
    let before = (std::fs::read_to_string(&mk).unwrap(), std::fs::metadata(&mk).unwrap().modified().unwrap(), std::fs::read(d.path().join("state/tuning.jsonl")).unwrap());
    assert_eq!(cmd_tune(&ctx, &TuneArgs::default()).unwrap(), 0);
    let after = (std::fs::read_to_string(&mk).unwrap(), std::fs::metadata(&mk).unwrap().modified().unwrap(), std::fs::read(d.path().join("state/tuning.jsonl")).unwrap());
    assert_eq!(before, after);
}

#[test]
fn sampler_stops_promptly_and_degrades_without_proc_files() {
    let d = tempfile::tempdir().unwrap();
    let s = Sampler::start(d.path().to_path_buf());
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    let (peaks, notes) = s.stop();
    assert!(t.elapsed() < Duration::from_millis(500), "sampler did not stop promptly");
    assert!(peaks.samples >= 1);
    assert!(notes.iter().any(|n| n.contains("unavailable")));
}

/// `cargo test --test tune bench -- --ignored --nocapture`: cost of one sample on this host.
#[test]
#[ignore]
fn bench_sample_cost() {
    let t = Instant::now();
    let n = 2000;
    let mut p = Peaks::default();
    for _ in 0..n {
        let (r, _) = tune::read_proc(std::path::Path::new("/proc"));
        p.update(&r);
    }
    println!("sampler: {:?} per sample (3 file groups)", t.elapsed() / n);
}
