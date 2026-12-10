//! Fast mode: switching gentoo between rsync and git (with the tree kept and put back), parallel
//! build options, the fast workflows.
mod common;
use common::*;
use port_cli::commands::{cmd_sync_fast, cmd_to_git, cmd_to_rsync, Ctx, GIT_CONF};
use port_cli::config::Config;
use port_cli::runner::executor::Executor;
use port_cli::workflow::update::{self, Jobs, Tools, UpdateOptions};
use std::path::{Path, PathBuf};

struct Sys {
    d: tempfile::TempDir,
}

impl Sys {
    /// gentoo on rsync at <tmp>/repos/gentoo (one file in it), an emaint that "clones" by
    /// creating .git when `ok`, git and portageq present.
    fn new(ok: bool) -> Sys {
        let d = tempfile::tempdir().unwrap();
        let s = Sys { d };
        let repo = s.repo();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("rsync-tree"), "old").unwrap();
        std::fs::create_dir_all(s.p("etc/portage/repos.conf")).unwrap();
        std::fs::write(s.p("etc/portage/repos.conf/gentoo.conf"), format!("[gentoo]\nlocation = {}\nsync-type = rsync\nsync-uri = rsync://rsync.gentoo.org/gentoo-portage\n", repo.display())).unwrap();
        let bin = s.p("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let body = if ok {
            format!("echo \"$@\" >> '{0}/emaint.args'\n/bin/mkdir -p '{1}/.git' && echo cloned > '{1}/tree'", s.d.path().display(), repo.display())
        } else {
            format!("echo \"$@\" >> '{}/emaint.args'\necho 'fatal: unable to access' >&2\nexit 1", s.d.path().display())
        };
        write_script(&bin, "emaint", &body);
        write_script(&bin, "git", "exit 0");
        write_script(&bin, "portageq", "echo 'DISTDIR=\"/var/cache/distfiles\"'\necho 'PKGDIR=\"/var/cache/binpkgs\"'");
        s
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.d.path().join(rel)
    }
    fn repo(&self) -> PathBuf {
        self.p("repos/gentoo")
    }
    fn conf(&self) -> PathBuf {
        self.p("etc/portage/repos.conf").join(GIT_CONF)
    }
    fn ctx(&self) -> Ctx {
        let mut cfg = Config::default();
        cfg.paths.etc_dir = self.p("etc");
        cfg.paths.state_dir = Some(self.p("state"));
        cfg.output.save_session_logs = false;
        cfg.update.eix_update = false;
        Ctx { cfg, exec: Executor::with_path(self.p("bin")), euid: 0, no_tui: true }
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

#[test]
fn to_git_and_back_keeps_the_tree() {
    let s = Sys::new(true);
    let ctx = s.ctx();
    assert_eq!(cmd_to_git(&ctx, &mut answers(&["y", "n"]), true).unwrap(), 0);
    let conf = read(&s.conf());
    assert!(conf.contains("[gentoo]\nsync-type = git\nsync-uri = https://github.com/gentoo-mirror/gentoo.git\nsync-depth = 1\n"), "{conf}");
    assert_eq!(read(&s.p("emaint.args")).trim(), "sync -r gentoo");
    assert_eq!(read(&s.repo().join("tree")), "cloned\n", "fresh clone in place");
    let aside = s.p("repos/gentoo.port-rsync");
    assert_eq!(read(&aside.join("rsync-tree")), "old", "the rsync tree is kept aside");
    // repos.conf now says git: nothing to do
    assert_eq!(cmd_to_git(&ctx, &mut answers(&[]), true).unwrap(), 0);
    assert_eq!(read(&s.p("emaint.args")).lines().count(), 1);
    // and back: the kept tree returns, the clone is moved aside and removed on request
    assert_eq!(cmd_to_rsync(&ctx, &mut answers(&["y", "y"])).unwrap(), 0);
    assert!(!s.conf().exists());
    assert_eq!(read(&s.repo().join("rsync-tree")), "old");
    assert!(!aside.exists() && !s.p("repos/gentoo.port-git").exists());
    assert_eq!(cmd_to_rsync(&ctx, &mut answers(&[])).unwrap(), 1, "nothing left to undo");
}

#[test]
fn failed_clone_puts_everything_back() {
    let s = Sys::new(false);
    assert_ne!(cmd_to_git(&s.ctx(), &mut answers(&["y"]), true).unwrap(), 0);
    assert!(!s.conf().exists(), "repos.conf file removed again");
    assert_eq!(read(&s.repo().join("rsync-tree")), "old", "rsync tree back in place");
    assert!(!s.p("repos/gentoo.port-rsync").exists());
}

#[test]
fn to_git_refusals_change_nothing() {
    // declined
    let s = Sys::new(true);
    assert_eq!(cmd_to_git(&s.ctx(), &mut answers(&["n"]), true).unwrap(), port_cli::exitcode::CANCELLED);
    assert!(!s.conf().exists() && !s.p("emaint.args").exists());
    // DISTDIR inside the tree
    write_script(&s.p("bin"), "portageq", &format!("echo 'DISTDIR=\"{}/distfiles\"'\necho 'PKGDIR=\"/var/cache/binpkgs\"'", s.repo().display()));
    let e = cmd_to_git(&s.ctx(), &mut answers(&["y"]), true).unwrap_err().to_string();
    assert!(e.contains("DISTDIR"), "{e}");
    // not root
    let user = Ctx { euid: 1000, ..s.ctx() };
    assert!(cmd_to_git(&user, &mut answers(&["y"]), true).is_err());
    assert!(!s.conf().exists());
    assert_eq!(read(&s.repo().join("rsync-tree")), "old");
}

#[test]
fn repos_conf_as_a_single_file_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let pd = d.path().join("portage");
    std::fs::create_dir_all(&pd).unwrap();
    std::fs::write(pd.join("repos.conf"), "[gentoo]\n").unwrap();
    let loc = d.path().join("gentoo");
    let why = port_cli::commands::blockers(&loc, &pd, Some(&loc.join("distfiles")), Some(Path::new("/var/cache/binpkgs")));
    assert_eq!(why.len(), 2, "{why:?}");
    assert!(why[0].contains("single file") && why[1].contains("DISTDIR"));
}

#[test]
fn parallel_jobs_scale_with_cpus_and_memory() {
    const GIB: u64 = 1024 * 1024;
    assert_eq!(Jobs::auto(12, 16 * GIB), Jobs { jobs: 2, load: 12 }, "memory limits it");
    assert_eq!(Jobs::auto(12, 64 * GIB), Jobs { jobs: 3, load: 12 });
    assert_eq!(Jobs::auto(64, 512 * GIB).jobs, 4, "at most 4");
    assert_eq!(Jobs::auto(4, 64 * GIB).args(), Vec::<String>::new(), "one job: no options");
    assert_eq!(Jobs::auto(12, 64 * GIB).args(), ["--jobs=3", "--load-average=12"]);
}

#[test]
fn fast_workflows() {
    let cfg = Config::default();
    let j = Jobs { jobs: 2, load: 12 };
    let wf = update::build_fast(&cfg, &UpdateOptions::default(), &["app-editors/vim:0".into()], j);
    assert_eq!(wf.steps.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), [update::FAST, update::PRESERVED], "no dependency cleanup");
    let a = &wf.steps[0].arguments;
    assert_eq!(a[..4], ["--ask", "--verbose", "--update", "--oneshot"]);
    for want in ["--dynamic-deps=n", "--jobs=2", "--load-average=12", "app-editors/vim:0"] {
        assert!(a.iter().any(|x| x == want), "{want} in {a:?}");
    }
    assert!(!a.iter().any(|x| x == "@world" || x == "--deep"));
    let p = update::build_fast(&cfg, &UpdateOptions { pretend: true, ..Default::default() }, &["a/b".into()], j);
    assert_eq!(p.steps.len(), 1);
    assert!(!p.steps[0].requires_root && !p.steps[0].arguments.iter().any(|x| x.starts_with("--jobs")));
    // sync without waiting for eix-update
    let tools = Tools { emaint: true, eix_by_sync_hook: false };
    assert_eq!(update::build_sync(&cfg, &tools, true).steps.len(), 2);
    assert_eq!(update::build_sync(&cfg, &tools, false).steps.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), [update::SYNC]);
    // fast: Portage's scheduler, one job per repository
    let f = update::build_sync_fast(&cfg, 5);
    assert_eq!((f.steps.len(), f.steps[0].program.as_str(), f.steps[0].arguments.clone()), (1, "emerge", vec!["--sync".to_string(), "--jobs=5".to_string()]));
    assert_eq!(update::build_sync_fast(&cfg, 1).steps[0].arguments, ["--sync"]);
    // install: same options
    let o = port_cli::workflow::install::InstallOptions { fast: Some(j), ..Default::default() };
    let a = port_cli::workflow::install::build_with(&["a/b".into()], &cfg, &o).steps[0].arguments.clone();
    assert!(a.iter().any(|x| x == "--jobs=2") && a.iter().any(|x| x == "--dynamic-deps=n"), "{a:?}");
}

#[test]
fn fast_sync_offers_once_and_turns_the_eix_hook_off() {
    use std::os::unix::fs::PermissionsExt;
    let s = Sys::new(true);
    let hook = s.p("etc/portage/postsync.d/50-eix");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\neix-update\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    write_script(&s.p("bin"), "eix-update", "exit 0");
    write_script(&s.p("bin"), "emerge", &format!("echo \"$@\" >> '{}/emerge.args'", s.d.path().display()));
    let ctx = s.ctx();
    // git: no; hook: yes
    let mut a = answers(&["n", "y"]);
    assert_eq!(cmd_sync_fast(&ctx, &mut a).unwrap(), 0);
    assert_eq!(a.1.iter().filter(|q| q.contains("[y/N]")).count(), 2, "{:?}", a.1);
    assert_eq!(std::fs::metadata(&hook).unwrap().permissions().mode() & 0o111, 0, "hook no longer executable");
    assert!(!port_cli::backend::eix::sync_hook_runs_eix(&s.p("etc/portage")));
    assert!(read(&s.p("emerge.args")).starts_with("--sync"), "Portage's own sync, not emaint");
    assert!(!s.conf().exists(), "declined: gentoo stays on rsync");
    // next time: nothing is asked (the git offer was declined, the hook is off)
    let mut b = answers(&[]);
    assert_eq!(cmd_sync_fast(&ctx, &mut b).unwrap(), 0);
    assert!(!b.1.iter().any(|q| q.contains("[y/N]")), "{:?}", b.1);
    assert_eq!(read(&s.p("emerge.args")).lines().count(), 2);
}
