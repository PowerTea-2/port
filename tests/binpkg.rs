mod common;
use common::*;
use port_cli::backend::{binpkg, emerge};
use port_cli::commands::{cmd_install, Ctx};
use port_cli::config::{BinpkgMode, Config, UpdateConfig};
use port_cli::runner::executor::Executor;
use port_cli::workflow::update::{self, Tools, UpdateOptions};
use port_cli::workflow::{install, execute};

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
    let w = update::build(&Config::default(), &UpdateOptions::default(), &Tools { emaint: true, ..Default::default() });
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
        &Tools { emaint: true, ..Default::default() },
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


fn mock_ctx(bin: &std::path::Path, etc: &std::path::Path) -> Ctx {
    let mut cfg = Config::default();
    cfg.paths.etc_dir = etc.to_path_buf();
    // Never the real vdb or /var/lib/port.
    let root = etc.parent().unwrap();
    cfg.paths.vdb = root.join("vdb");
    cfg.paths.state_dir = Some(root.join("state"));
    cfg.paths.emerge_log = root.join("emerge.log");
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
    let mut p = answers(&["y"]);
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
    let mut p = answers(&["n"]);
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

#[test]
fn install_asks_portage_for_suggestions_only_and_keeps_installed_packages() {
    let a = install::build_with(&v(&["a/b"]), &Config::default(), &install::InstallOptions { autounmask: true, ..Default::default() }).steps[0].arguments.clone();
    assert_eq!(a, v(&["--ask", "--verbose", "--quiet-build=y", "--noreplace", "--autounmask=y", "--autounmask-write=n", "a/b"]));
    let r = install::build_with(&v(&["a/b"]), &Config::default(), &install::InstallOptions { reinstall: true, ..Default::default() }).steps[0].arguments.clone();
    assert!(!r.contains(&"--noreplace".to_string()) && !r.iter().any(|x| x.starts_with("--autounmask")));
}

#[test]
fn update_skips_a_fresh_sync_unless_asked() {
    use port_cli::cli::UpdateArgs;
    use port_cli::commands::cmd_update;
    let d = tempfile::tempdir().unwrap();
    let (bin, etc) = (d.path().join("bin"), d.path().join("etc"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(etc.join("portage/repos.conf")).unwrap();
    std::fs::write(etc.join("portage/repos.conf/gentoo.conf"), "[gentoo]\nlocation = /var/db/repos/gentoo\nsync-type = rsync\n").unwrap();
    let calls = d.path().join("calls");
    for tool in ["emaint", "emerge"] {
        write_script(&bin, tool, &format!("echo {tool} \"$@\" >> '{}'", calls.display()));
    }
    let mut ctx = mock_ctx(&bin, &etc);
    (ctx.cfg.update.eix_update, ctx.cfg.update.depclean, ctx.cfg.update.preserved_rebuild, ctx.cfg.behavior.autounmask) = (false, false, false, false);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let synced = |hours_ago: u64| std::fs::write(&ctx.cfg.paths.emerge_log, format!("{}: === Sync completed for gentoo\n", now - hours_ago * 3600)).unwrap();
    let run = |ctx: &Ctx, a: &UpdateArgs| {
        let _ = std::fs::remove_file(&calls);
        assert_eq!(cmd_update(ctx, a).unwrap(), 0);
        std::fs::read_to_string(&calls).unwrap().contains("emaint")
    };
    synced(1);
    assert!(!run(&ctx, &UpdateArgs::default()), "synced 1 h ago: skipped");
    assert!(run(&ctx, &UpdateArgs { sync: true, ..Default::default() }), "--sync forces it");
    synced(13);
    assert!(run(&ctx, &UpdateArgs::default()), "13 h ago: synced");
    synced(1);
    ctx.cfg.update.min_sync_hours = 0;
    assert!(run(&ctx, &UpdateArgs::default()), "0 = always");
    ctx.cfg.update.min_sync_hours = 12;
    std::fs::write(etc.join("portage/repos.conf/guru.conf"), "[guru]\nlocation = /var/db/repos/guru\nsync-type = git\n").unwrap();
    assert!(run(&ctx, &UpdateArgs::default()), "guru never synced: sync");
}

#[test]
fn autounmask_retry_resumes_at_the_failed_step_of_an_update() {
    use port_cli::commands::cmd_update;
    use port_cli::cli::UpdateArgs;
    let d = tempfile::tempdir().unwrap();
    let (bin, etc) = (d.path().join("bin"), d.path().join("etc"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(etc.join("portage")).unwrap();
    let calls = d.path().join("calls");
    let kw = etc.join("portage/package.accept_keywords/port-autounmask");
    write_script(&bin, "emaint", &format!("echo emaint \"$@\" >> '{}'", calls.display()));
    write_script(
        &bin,
        "emerge",
        &format!(
            "echo emerge \"$@\" >> '{c}'\ncase \"$*\" in *@world*) if [ ! -e '{k}' ]; then echo 'The following keyword changes are necessary to proceed:'; echo '=a/b-2 ~amd64'; echo; exit 1; fi;; esac\nexit 0",
            c = calls.display(),
            k = kw.display()
        ),
    );
    let mut ctx = mock_ctx(&bin, &etc);
    ctx.cfg.update.eix_update = false;
    ctx.cfg.update.depclean = false;
    ctx.cfg.update.preserved_rebuild = false;
    // cmd_update reads answers from stdin; auto_apply lets the routine keyword change through.
    ctx.cfg.autounmask.auto_apply = true;
    assert_eq!(cmd_update(&ctx, &UpdateArgs::default()).unwrap(), 0);
    let log = std::fs::read_to_string(&calls).unwrap();
    let l: Vec<&str> = log.lines().collect();
    assert_eq!(l.len(), 3, "sync once, @world twice:\n{log}");
    assert!(l[0].starts_with("emaint"));
    assert!(l[1].contains("--autounmask-write=n") && l[2].contains("@world"));
    assert!(std::fs::read_to_string(&kw).unwrap().contains("=a/b-2 ~amd64"));
}

#[test]
fn slot_conflict_offers_a_deeper_backtrack() {
    let d = tempfile::tempdir().unwrap();
    let (bin, etc) = (d.path().join("bin"), d.path().join("etc"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(etc.join("portage")).unwrap();
    let calls = d.path().join("calls");
    write_script(
        &bin,
        "emerge",
        &format!(
            "echo \"$@\" >> '{}'\ncase \"$*\" in *--backtrack=100*) exit 0;; esac\necho '!!! Multiple package instances within a single package slot have been pulled'\nexit 1",
            calls.display()
        ),
    );
    let ctx = mock_ctx(&bin, &etc);
    assert_eq!(cmd_install(&ctx, &v(&["a/b"]), false, false, BinpkgMode::Inherit, &mut answers(&["1"])).unwrap(), 0);
    let log = std::fs::read_to_string(&calls).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.lines().nth(1).unwrap().contains("--backtrack=100 a/b"), "{log}");
    // declined: one run, failure code kept
    std::fs::remove_file(&calls).unwrap();
    assert_eq!(cmd_install(&ctx, &v(&["a/b"]), false, false, BinpkgMode::Inherit, &mut answers(&[""])).unwrap(), 1);
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
}

#[test]
fn pretend_is_not_recalculated_for_an_unchanged_state() {
    use port_cli::cli::UpdateArgs;
    use port_cli::commands::cmd_update;
    let d = tempfile::tempdir().unwrap();
    let (bin, etc) = (d.path().join("bin"), d.path().join("etc"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(etc.join("portage")).unwrap();
    let calls = d.path().join("calls");
    write_script(&bin, "emerge", &format!("echo run >> '{}'\necho '[ebuild     U  ] a/b-2 [1]'\necho\necho 'Total: 1 package (1 upgrade), Size of downloads: 0 KiB'", calls.display()));
    let mut ctx = mock_ctx(&bin, &etc);
    let world = d.path().join("world");
    std::fs::write(&world, "a/b\n").unwrap();
    ctx.cfg.paths.world_file = world.clone();
    ctx.cfg.paths.repos_dir = d.path().join("repos");
    ctx.cfg.paths.pkgdir = d.path().join("binpkgs");
    let a = UpdateArgs { pretend: true, ..Default::default() };
    let runs = || std::fs::read_to_string(&calls).unwrap_or_default().lines().count();
    assert_eq!(cmd_update(&ctx, &a).unwrap(), 0);
    assert_eq!(cmd_update(&ctx, &a).unwrap(), 0);
    assert_eq!(runs(), 1, "second preview came from the cache");
    std::thread::sleep(std::time::Duration::from_millis(15));
    std::fs::write(&world, "a/b\nc/d\n").unwrap();
    assert_eq!(cmd_update(&ctx, &a).unwrap(), 0);
    assert_eq!(runs(), 2, "a changed world file recalculates");
    let with_bdeps = UpdateArgs { pretend: true, with_bdeps: true, ..Default::default() };
    assert_eq!(cmd_update(&ctx, &with_bdeps).unwrap(), 0);
    assert_eq!(runs(), 3, "different arguments recalculate");
}
