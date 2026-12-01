//! Autounmask lifecycle (persistent, temporary, one-shot, revert, journal) and failed-build
//! recovery (Tier 1). Mock emerge only; never the real /etc/portage, vdb or /var/lib/port.
mod common;
use common::*;
use port_cli::cli::{AutounmaskAction, AutounmaskArgs};
use port_cli::commands::{change_journal, cmd_autounmask, cmd_install, Ctx};
use port_cli::config::{BinpkgMode, Config};
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use port_cli::workflow::config_journal::{self, Mode};
use port_cli::workflow::diagnose::{classify_build, BuildFailure};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

struct Script(VecDeque<&'static str>, Vec<String>);
impl Prompter for Script {
    fn ask(&mut self, q: &str) -> std::io::Result<Option<String>> {
        self.1.push(q.to_string());
        Ok(self.0.pop_front().map(String::from))
    }
    fn say(&mut self, s: &str) {
        self.1.push(s.to_string());
    }
}
fn answers(a: &[&'static str]) -> Script {
    Script(a.iter().copied().collect(), Vec::new())
}

struct Env {
    _d: tempfile::TempDir,
    root: PathBuf,
}
impl Env {
    fn new() -> Self {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        for x in ["bin", "etc/portage", "vdb", "state"] {
            std::fs::create_dir_all(root.join(x)).unwrap();
        }
        Env { _d: d, root }
    }
    fn p(&self, s: &str) -> PathBuf {
        self.root.join(s)
    }
    fn emerge(&self, body: &str) {
        write_script(&self.p("bin"), "emerge", &format!("echo \"$@\" >> '{}'\n{body}", self.p("calls").display()));
    }
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.p("calls")).unwrap_or_default().lines().map(String::from).collect()
    }
    fn ctx(&self) -> Ctx {
        let mut cfg = Config::default();
        cfg.paths.etc_dir = self.p("etc");
        cfg.paths.vdb = self.p("vdb");
        cfg.paths.state_dir = Some(self.p("state"));
        cfg.paths.emerge_log = self.p("emerge.log");
        cfg.paths.repos_dir = self.p("repos");
        cfg.output.save_session_logs = false;
        Ctx { cfg, exec: Executor::with_path(&self.p("bin")), euid: 0, no_tui: true }
    }
    fn kw_file(&self) -> PathBuf {
        self.p("etc/portage/package.accept_keywords/port-autounmask")
    }
    /// emerge that needs `=a/b-1 ~amd64` until it is configured.
    fn keyword_emerge(&self) {
        self.emerge(&format!(
            "if [ -e '{}' ] && /bin/grep -q 'a/b' '{}'; then exit 0; fi\n[ \"$ACCEPT_KEYWORDS\" = '~amd64' ] && exit 0\necho 'The following keyword changes are necessary to proceed:'\necho '# required by a/b (argument)'\necho '=a/b-1 ~amd64'\necho\nexit 1",
            self.kw_file().display(),
            self.kw_file().display()
        ));
    }
}

fn install(e: &Env, s: &mut Script) -> i32 {
    cmd_install(&e.ctx(), &["a/b".to_string()], false, false, BinpkgMode::Inherit, s).unwrap()
}

fn journal(e: &Env) -> Vec<config_journal::Entry> {
    config_journal::load(&change_journal(&e.ctx()))
}

#[test]
fn persistent_is_the_default_and_is_journaled_with_the_build_result() {
    let e = Env::new();
    e.keyword_emerge();
    let mut s = answers(&["y"]);
    assert_eq!(install(&e, &mut s), 0);
    let j = journal(&e);
    assert_eq!(j.len(), 1);
    assert_eq!((j[0].id, j[0].mode, j[0].kind.as_str(), j[0].cp.as_str()), (1, Mode::Persistent, "keyword", "a/b"));
    assert_eq!(j[0].result.as_deref(), Some("success"));
    assert!(std::fs::read_to_string(e.kw_file()).unwrap().contains("=a/b-1 ~amd64"));
    assert!(s.1.iter().any(|l| l.contains("+ #1 =a/b-1 ~amd64 (persistent)")), "user is told: {:?}", s.1);
    assert!(s.1.iter().any(|l| l.contains("sudo port autounmask revert 1")));
}

#[test]
fn temporary_entry_is_removed_after_the_run_when_nothing_is_installed() {
    let e = Env::new();
    e.keyword_emerge();
    let mut s = answers(&["t"]);
    assert_eq!(install(&e, &mut s), 0);
    assert!(!e.kw_file().exists(), "temporary entry removed, emptied port file removed");
    assert!(journal(&e).is_empty());
    let ev = config_journal::read_events(&change_journal(&e.ctx()));
    assert_eq!(ev.iter().map(|x| x.event.as_str()).collect::<Vec<_>>(), ["added", "result", "removed"]);
    assert_eq!(ev[2].reason, "temporary");
    assert_eq!(e.calls().len(), 2);
}

#[test]
fn remasking_an_installed_package_warns_and_needs_confirmation() {
    let e = Env::new();
    e.keyword_emerge();
    std::fs::create_dir_all(e.p("vdb/a/b-1")).unwrap();
    // decline removal: kept, converted to persistent
    let mut s = answers(&["t", "n"]);
    assert_eq!(install(&e, &mut s), 0);
    assert!(s.1.iter().any(|l| l.contains("is installed") && l.contains("downgrade")), "{:?}", s.1);
    let j = journal(&e);
    assert_eq!((j.len(), j[0].mode), (1, Mode::Persistent));
    assert!(e.kw_file().exists());

    // confirm removal on a fresh setup
    let e = Env::new();
    e.keyword_emerge();
    std::fs::create_dir_all(e.p("vdb/a/b-1")).unwrap();
    let mut s = answers(&["t", "y"]);
    assert_eq!(install(&e, &mut s), 0);
    assert!(!e.kw_file().exists());
    assert!(journal(&e).is_empty());
}

#[test]
fn one_shot_writes_nothing_and_sets_accept_keywords_for_the_retry() {
    let e = Env::new();
    e.keyword_emerge();
    let mut s = answers(&["o"]);
    assert_eq!(install(&e, &mut s), 0);
    assert!(!e.p("etc/portage/package.accept_keywords").exists());
    assert!(config_journal::read_events(&change_journal(&e.ctx())).is_empty());
    assert!(s.1.iter().any(|l| l.contains("WHOLE transaction")));
}

fn revert(e: &Env, targets: &[&str], all: bool, s: &mut Script) -> i32 {
    let a = AutounmaskArgs {
        action: Some(AutounmaskAction::Revert { targets: targets.iter().map(|t| t.to_string()).collect(), all }),
        packages: vec![],
        revert: false,
        list: false,
        tidy: false,
    };
    cmd_autounmask(&e.ctx(), &a, s).unwrap()
}

#[test]
fn revert_by_number_by_package_and_all_touches_only_marked_blocks() {
    let e = Env::new();
    e.keyword_emerge();
    assert_eq!(install(&e, &mut answers(&["y"])), 0);
    let user = e.p("etc/portage/package.accept_keywords/mine");
    std::fs::write(&user, "=a/b-1 ~amd64\n").unwrap();
    // unknown target
    assert_eq!(revert(&e, &["#9"], false, &mut answers(&[])), 3);
    // decline
    assert_eq!(revert(&e, &["#1"], false, &mut answers(&["n"])), 4);
    assert!(e.kw_file().exists());
    // by number
    assert_eq!(revert(&e, &["1"], false, &mut answers(&["y"])), 0);
    assert!(!e.kw_file().exists());
    assert_eq!(std::fs::read_to_string(&user).unwrap(), "=a/b-1 ~amd64\n", "user lines untouched");
    let ev = config_journal::read_events(&change_journal(&e.ctx()));
    assert_eq!(ev.last().unwrap().reason, "revert");
    // by package, with installed warning
    std::fs::remove_file(&user).unwrap();
    std::fs::remove_file(e.p("calls")).unwrap();
    assert_eq!(install(&e, &mut answers(&["y"])), 0);
    std::fs::create_dir_all(e.p("vdb/a/b-1")).unwrap();
    let mut s = answers(&["y"]);
    assert_eq!(revert(&e, &["a/b"], false, &mut s), 0);
    assert!(s.1.iter().any(|q| q.contains("anyway")));
    assert!(journal(&e).is_empty());
    // --all with nothing left
    assert_eq!(revert(&e, &[], true, &mut answers(&[])), 0);
}

#[test]
fn build_failure_classes_from_fixtures() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/buildfail");
    for (f, want) in [
        ("parallel-make.log", BuildFailure::ParallelMake),
        ("oom.log", BuildFailure::OutOfMemory),
        ("disk-full.log", BuildFailure::DiskFull),
        ("lto.log", BuildFailure::FlagsOrLto),
        ("other.log", BuildFailure::Other),
    ] {
        let lines: Vec<String> = std::fs::read_to_string(dir.join(f)).unwrap().lines().map(String::from).collect();
        assert_eq!(classify_build(&lines), want, "{f}");
    }
}

/// emerge that fails to build a/b with the given log until `ok_if` (a shell test) holds.
fn failing_build(e: &Env, fixture: &str, ok_if: &str) {
    let log = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/buildfail").join(fixture);
    e.emerge(&format!(
        "if {ok_if}; then exit 0; fi\necho ' * ERROR: a/b-1::gentoo failed (compile phase):'\necho \" * The complete build log is located at '{}'.\"\nexit 1",
        log.display()
    ));
}

#[test]
fn race_is_retried_with_j1_in_the_child_environment_only() {
    let e = Env::new();
    failing_build(&e, "parallel-make.log", "[ \"$MAKEOPTS\" = '-j1' ]");
    let mut s = answers(&["1"]);
    assert_eq!(install(&e, &mut s), 0);
    assert!(s.1.iter().any(|l| l.contains("Looks like: parallel-make race")), "{:?}", s.1);
    assert!(s.1.iter().any(|l| l.contains("runs:   MAKEOPTS=-j1 emerge")), "exact command shown: {:?}", s.1);
    assert_eq!(e.calls().len(), 2);
    assert!(!e.p("etc/portage/package.env").exists(), "-j1 writes nothing");
}

#[test]
fn lto_failure_falls_back_through_a_revertible_package_env_block() {
    let e = Env::new();
    let env_file = e.p("etc/portage/env/port-a_b.conf");
    failing_build(&e, "lto.log", &format!("[ -e '{}' ]", env_file.display()));
    let mut s = answers(&["1"]);
    assert_eq!(install(&e, &mut s), 0);
    let pe = std::fs::read_to_string(e.p("etc/portage/package.env/port-autounmask")).unwrap();
    assert!(pe.contains("a/b port-a_b.conf") && pe.contains("# >>> port autounmask"));
    let body = std::fs::read_to_string(&env_file).unwrap();
    assert!(body.contains("CFLAGS=\"${CFLAGS} -O2 -fno-lto\""));
    let j = journal(&e);
    assert_eq!((j[0].kind.as_str(), j[0].result.as_deref()), ("env", Some("success")));
    // reverting through the journal removes the block and the env file
    assert_eq!(revert(&e, &["1"], false, &mut answers(&["y"])), 0);
    assert!(!env_file.exists() && !e.p("etc/portage/package.env/port-autounmask").exists());
}

#[test]
fn unknown_failure_points_at_the_log_and_doctor_report() {
    let e = Env::new();
    failing_build(&e, "other.log", "false");
    let mut s = answers(&[""]);
    assert_eq!(install(&e, &mut s), 1);
    assert!(s.1.iter().any(|l| l.contains("other.log")));
    assert!(s.1.iter().any(|l| l.contains("port doctor --report")));
    assert_eq!(e.calls().len(), 1, "nothing retried without a choice");
}
