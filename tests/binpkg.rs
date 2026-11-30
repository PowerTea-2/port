mod common;
use common::*;
use port_cli::backend::{binpkg, emerge};
use port_cli::commands::{cmd_install, Ctx};
use port_cli::config::{BinpkgMode, Config, UpdateConfig};
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use port_cli::workflow::update::{self, Tools, UpdateOptions};
use port_cli::workflow::{install, execute};
use std::collections::VecDeque;

fn v(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

#[test]
fn every_policy_maps_to_one_native_flag() {
    let atoms = v(&["app-editors/neovim"]);
    for (mode, flag) in [
        (BinpkgMode::Local, "--usepkg"),
        (BinpkgMode::Remote, "--getbinpkg"),
        (BinpkgMode::LocalOnly, "--usepkgonly"),
        (BinpkgMode::RemoteOnly, "--getbinpkgonly"),
    ] {
        let a = emerge::install(&atoms, true, false, mode);
        assert_eq!(a.iter().filter(|x| x.starts_with("--usepkg") || x.starts_with("--getbinpkg")).count(), 1, "{mode:?}");
        assert!(a.contains(&flag.to_string()), "{mode:?}");
        let w = emerge::world_update(&UpdateConfig::default(), true, false, false, mode);
        assert!(w.contains(&flag.to_string()), "{mode:?}");
        assert_eq!(w.last().unwrap(), "@world");
    }
}

#[test]
fn inherit_is_byte_identical_to_v01_arguments() {
    assert_eq!(
        emerge::install(&v(&["a/b", "c/d"]), true, false, BinpkgMode::Inherit),
        v(&["--ask", "--verbose", "--quiet-build=y", "a/b", "c/d"])
    );
    assert_eq!(
        emerge::world_update(&UpdateConfig::default(), true, false, false, BinpkgMode::Inherit),
        v(&["--ask", "--verbose", "--update", "--deep", "--newuse", "--quiet-build=y", "@world"])
    );
    let w = update::build(&Config::default(), &UpdateOptions::default(), &Tools { emaint: true });
    for s in &w.steps {
        assert!(!s.arguments.iter().any(|a| a.contains("pkg")), "{}", s.name);
    }
}

#[test]
fn only_modes_have_no_source_fallback_flags_and_keep_ask() {
    for m in [BinpkgMode::LocalOnly, BinpkgMode::RemoteOnly] {
        let w = install::build(&v(&["a/b"]), &Config::default(), false, m);
        let a = &w.steps[0].arguments;
        assert!(a.contains(&"--ask".to_string()));
        assert!(!a.contains(&"--usepkg".to_string()) && !a.contains(&"--getbinpkg".to_string()));
        assert!(w.steps[0].note.as_ref().unwrap().contains("no compiling"));
    }
}

#[test]
fn non_only_modes_do_not_claim_binary_only() {
    let w = install::build(&v(&["a/b"]), &Config::default(), false, BinpkgMode::Remote);
    let n = w.steps[0].note.clone().unwrap();
    assert!(n.contains("compiles when no suitable binary"), "{n}");
}

#[test]
fn update_world_gets_policy_but_not_other_stages() {
    let w = update::build(
        &Config::default(),
        &UpdateOptions { binpkg: BinpkgMode::Remote, ..Default::default() },
        &Tools { emaint: true },
    );
    let world = w.steps.iter().find(|s| s.name == update::WORLD).unwrap();
    assert!(world.arguments.contains(&"--getbinpkg".to_string()));
    for s in w.steps.iter().filter(|s| s.name != update::WORLD) {
        assert!(!s.arguments.contains(&"--getbinpkg".to_string()), "{}", s.name);
    }
}

#[test]
fn status_is_read_only_and_redacts_secrets() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    let etc = d.path().join("etc");
    std::fs::create_dir_all(bin.clone()).unwrap();
    std::fs::create_dir_all(etc.join("portage")).unwrap();
    let marker = d.path().join("EMERGE_WAS_RUN");
    write_script(&bin, "emerge", &format!("echo ran > '{}'", marker.display()));
    write_script(
        &bin,
        "portageq",
        "echo 'PKGDIR=\"/nonexistent-pkgdir\"'\necho 'BINPKG_FORMAT=\"gpkg\"'\necho 'PORTAGE_BINHOST=\"https://u:hunter2@bh.example/pk?token=abc\"'\necho 'FEATURES=\"binpkg-request-signature getbinpkg\"'\necho 'EMERGE_DEFAULT_OPTS=\"--usepkgonly\"'",
    );
    std::fs::write(
        etc.join("portage/binrepos.conf"),
        "[mine]\nsync-uri = https://admin:s3cret@mirror.example/binpackages\npriority = 2\n",
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.paths.etc_dir = etc;
    cfg.binpkg.mode = BinpkgMode::RemoteOnly;
    let out = binpkg::gather(&cfg, &Executor::with_path(bin.clone())).render();
    for secret in ["hunter2", "s3cret", "admin", "token=abc"] {
        assert!(!out.contains(secret), "leaked {secret}:\n{out}");
    }
    assert!(out.contains("***@mirror.example"));
    assert!(out.contains("remote-only"));
    assert!(out.contains("/nonexistent-pkgdir") && out.contains("does not exist"));
    assert!(out.contains("gpkg"));
    assert!(out.contains("appears configured"));
    assert!(out.contains("EMERGE_DEFAULT_OPTS already contains --usepkgonly"));
    assert!(!marker.exists(), "status must never run emerge");
}

#[test]
fn status_never_assumes_a_binhost() {
    let d = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.paths.etc_dir = d.path().to_path_buf();
    cfg.binpkg.mode = BinpkgMode::Remote;
    let out = binpkg::gather(&cfg, &Executor::with_path(d.path())).render();
    assert!(out.contains("not detected"));
    assert!(out.contains("needs a remote binary repository"));
    assert!(out.contains("(unknown)"));
    assert!(out.contains("portageq not found"));
}

struct Script(VecDeque<String>);
impl Prompter for Script {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(self.0.pop_front())
    }
    fn say(&mut self, _: &str) {}
}

fn mock_ctx(bin: &std::path::Path, etc: &std::path::Path) -> Ctx {
    let mut cfg = Config::default();
    cfg.paths.etc_dir = etc.to_path_buf();
    cfg.output.save_session_logs = false;
    Ctx { cfg, exec: Executor::with_path(bin), euid: 0, no_tui: true }
}

#[test]
fn autounmask_is_reactive_one_run_per_attempt() {
    let d = tempfile::tempdir().unwrap();
    let (bin, etc) = (d.path().join("bin"), d.path().join("etc"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(etc.join("portage")).unwrap();
    let calls = d.path().join("calls");
    let kw = etc.join("portage/package.accept_keywords/port-autounmask");
    write_script(
        &bin,
        "emerge",
        &format!(
            "echo \"$@\" >> '{}'\nif [ -e '{}' ]; then echo done; exit 0; fi\necho 'The following keyword changes are necessary to proceed:'\necho '# required by a/b (argument)'\necho '=a/b-1 ~amd64'\necho\nexit 1",
            calls.display(),
            kw.display()
        ),
    );
    let ctx = mock_ctx(&bin, &etc);
    let mut p = Script(VecDeque::from(["y".to_string()]));
    let code = cmd_install(&ctx, &v(&["a/b"]), false, false, BinpkgMode::Remote, &mut p).unwrap();
    assert_eq!(code, 0);
    let log = std::fs::read_to_string(&calls).unwrap();
    assert_eq!(log.lines().count(), 2, "exactly: failed run + retry, no --pretend probe:\n{log}");
    assert!(!log.contains("--pretend"));
    assert!(log.lines().all(|l| l.contains("--getbinpkg")));
    assert!(std::fs::read_to_string(&kw).unwrap().contains("=a/b-1 ~amd64"));
}

#[test]
fn autounmask_declined_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let (bin, etc) = (d.path().join("bin"), d.path().join("etc"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(etc.join("portage")).unwrap();
    write_script(&bin, "emerge", "echo 'The following keyword changes are necessary to proceed:'\necho '=a/b-1 ~amd64'\nexit 1");
    let ctx = mock_ctx(&bin, &etc);
    let mut p = Script(VecDeque::from(["n".to_string()]));
    assert_eq!(cmd_install(&ctx, &v(&["a/b"]), false, false, BinpkgMode::Inherit, &mut p).unwrap(), 1);
    assert!(!etc.join("portage/package.accept_keywords").exists());
}

#[test]
fn workflow_step_notes_do_not_change_execution() {
    struct R;
    impl port_cli::workflow::StepRunner for R {
        fn run_step(&mut self, _: &port_cli::workflow::CommandStep) -> port_cli::workflow::StepOutcome {
            port_cli::workflow::StepOutcome::Success
        }
        fn capture(&mut self, _: &str, _: &[String]) -> Result<(i32, String), String> {
            Ok((0, String::new()))
        }
        fn confirm(&mut self, _: &str) -> bool { true }
        fn show(&mut self, _: &str) {}
        fn tool_available(&self, _: &str) -> bool { true }
        fn is_root(&self) -> bool { true }
    }
    let w = install::build(&v(&["a/b"]), &Config::default(), false, BinpkgMode::Local);
    assert!(execute(&w, &mut R).unwrap().complete());
}
