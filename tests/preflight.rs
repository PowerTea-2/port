mod common;
use common::*;
use port_cli::config::Config;
use port_cli::preflight::{is_read_only, run_tasks, summary_line, State, Task, WHITELIST};
use port_cli::runner::executor::Executor;
use std::time::{Duration, Instant};

fn cfg(d: &std::path::Path) -> Config {
    let mut c = Config::default();
    c.paths.etc_dir = d.join("etc");
    c.paths.distdir = d.to_path_buf();
    c.paths.portage_tmpdir = d.to_path_buf();
    c.paths.preserved_libs_registry = d.join("none");
    std::fs::create_dir_all(d.join("etc")).unwrap();
    c
}

#[test]
fn every_whitelisted_argv_is_read_only_and_has_no_write_flags() {
    for t in WHITELIST {
        if let Some(argv) = t.argv() {
            assert!(is_read_only(&argv), "{argv:?}");
            for bad in ["--sync", "--unmerge", "-C", "--depclean", "--update", "--ask", "--oneshot", "read", "--fix", "--pretend-fix"] {
                assert!(!argv.iter().any(|a| a == bad), "{t:?} uses {bad}");
            }
            assert_ne!(argv[0], "emerge", "preflight never invokes emerge");
        }
    }
    for bad in [&["emerge", "--sync"][..], &["emerge", "--oneshot", "--pretend", "--unmerge"], &["eselect", "news", "read"], &["glsa-check", "--fix", "all"], &["rm", "-rf", "/"], &["portage"]] {
        let v: Vec<String> = bad.iter().map(|s| s.to_string()).collect();
        assert!(!is_read_only(&v), "{v:?}");
    }
}

#[test]
fn hung_task_times_out_as_unavailable_within_the_timeout() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    write_script(&d.path().join("bin"), "eselect", "exec /bin/sleep 30");
    let exec = Executor::with_path(d.path().join("bin"));
    let t = Instant::now();
    let f = run_tasks(&[Task::News], &cfg(d.path()), &exec, Duration::from_millis(700));
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    assert_eq!(f[0].state, State::Unavailable);
    assert!(f[0].detail.contains("timed out") || f[0].detail == "unavailable", "{}", f[0].detail);
}

#[test]
fn a_killed_worker_command_does_not_affect_the_rest() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    write_script(&d.path().join("bin"), "eselect", "kill -9 $$");
    let exec = Executor::with_path(d.path().join("bin"));
    let f = run_tasks(&[Task::News, Task::PendingConfig, Task::PreservedLibs], &cfg(d.path()), &exec, Duration::from_secs(2));
    assert_eq!(f[0].state, State::Unavailable);
    assert_eq!(f[1].state, State::Clean);
    assert_eq!(f[2].state, State::Clean);
}

#[test]
fn facts_come_only_from_successful_checks() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    write_script(&d.path().join("bin"), "eselect", "echo 3");
    std::fs::write(d.path().join("etc/._cfg0000_x"), "").ok();
    let c = cfg(d.path());
    std::fs::write(c.paths.etc_dir.join("._cfg0000_x"), "x").unwrap();
    let exec = Executor::with_path(d.path().join("bin"));
    let f = run_tasks(&[Task::News, Task::PendingConfig, Task::Glsa], &c, &exec, Duration::from_secs(2));
    assert_eq!((f[0].state.clone(), f[0].count), (State::Attention, Some(3)));
    assert_eq!(f[1].count, Some(1));
    assert_eq!(f[2].state, State::Unavailable, "glsa-check missing => unavailable, not a claim");
    let line = summary_line(&f);
    assert!(line.contains("3 unread") && line.contains("1 check(s) unavailable"), "{line}");
}

#[test]
fn portageq_is_called_once_with_all_variables() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    write_script(&d.path().join("bin"), "portageq", &format!("echo \"$@\" >> '{}/calls'\necho 'PKGDIR=\"/var/cache/binpkgs\"'\necho 'FEATURES=\"buildpkg\"'", d.path().display()));
    let exec = Executor::with_path(d.path().join("bin"));
    let s = port_cli::backend::binpkg::gather(&Config::default(), &exec);
    assert_eq!(s.pkgdir.as_deref(), Some("/var/cache/binpkgs"));
    let calls = std::fs::read_to_string(d.path().join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "{calls}");
    let line = calls.lines().next().unwrap();
    for v in ["PKGDIR", "BINPKG_FORMAT", "PORTAGE_BINHOST", "FEATURES", "EMERGE_DEFAULT_OPTS"] {
        assert!(line.contains(v), "{line}");
    }
}

#[test]
fn raw_emerge_and_passthroughs_never_run_preflight() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    let section = |src: &str, start: &str| -> String {
        let s = &src[src.find(start).unwrap()..];
        let end = s[start.len()..].find("\npub fn ").or_else(|| s[start.len()..].find("\nfn ")).map_or(s.len(), |i| i + start.len());
        s[..end].to_string()
    };
    let install = read("install_cmd.rs");
    assert!(!section(&install, "pub fn cmd_raw_emerge").contains("preflight"));
    assert!(!section(&read("mod.rs"), "pub fn dispatch").contains("preflight::"), "dispatch itself must not run preflight");
    // the only spawn_all call sits in the dashboard; nothing blocks on the checks
    let all: String = std::fs::read_dir(&dir).unwrap().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap()).collect();
    assert_eq!(all.matches("preflight::run_all").count(), 0, "the dashboard no longer blocks on checks");
    assert_eq!(all.matches("preflight::spawn_all").count(), 1);
    assert!(section(&read("menu.rs"), "fn run_dashboard").contains("preflight::spawn_all"));
}

/// `cargo test --test preflight bench -- --ignored --nocapture` prints startup cost.
#[test]
#[ignore]
fn bench_preflight_cost() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("bin")).unwrap();
    write_script(&d.path().join("bin"), "eselect", "echo 0");
    let exec = Executor::with_path(d.path().join("bin"));
    let c = cfg(d.path());
    let t = Instant::now();
    let n = 20;
    for _ in 0..n {
        run_tasks(&port_cli::preflight::WHITELIST, &c, &exec, Duration::from_secs(5));
    }
    println!("preflight (6 tasks, parallel, fake eselect): {:?} per run", t.elapsed() / n);
}
