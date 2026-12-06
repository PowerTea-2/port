//! Phase 3 commands against fake tools and fixture files: resume, fetch, overlay, use, cpuflags.
//! Never the real /etc/portage, vdb, mtimedb or state dir.
mod common;
use common::*;
use port_cli::commands::Ctx;
use port_cli::config::Config;
use port_cli::maint;
use port_cli::runner::executor::Executor;
use port_cli::workflow::actions;
use std::path::PathBuf;


struct Env {
    _d: tempfile::TempDir,
    root: PathBuf,
}
impl Env {
    fn new() -> Self {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        for x in ["bin", "etc/portage", "vdb", "state", "repos/gentoo/profiles"] {
            std::fs::create_dir_all(root.join(x)).unwrap();
        }
        Env { _d: d, root }
    }
    fn p(&self, s: &str) -> PathBuf {
        self.root.join(s)
    }
    fn tool(&self, name: &str, body: &str) {
        write_script(&self.p("bin"), name, &format!("echo \"{name} $*\" >> '{}'\n{body}", self.p("calls").display()));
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
        cfg.paths.mtimedb = self.p("mtimedb");
        cfg.paths.world_file = self.p("world");
        cfg.output.save_session_logs = false;
        cfg.update.eix_update = false;
        Ctx { cfg, exec: Executor::with_path(self.p("bin")), euid: 0, no_tui: true }
    }
    fn actions(&self) -> Vec<actions::Action> {
        actions::load(&actions::path_in(&self.p("state")))
    }
    fn installed(&self, cpv: &str, iuse: &str, used: &str, repo: &str) {
        let d = self.p("vdb").join(cpv);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("IUSE"), iuse).unwrap();
        std::fs::write(d.join("USE"), used).unwrap();
        std::fs::write(d.join("SLOT"), "0").unwrap();
        std::fs::write(d.join("repository"), repo).unwrap();
    }
}

const MTIMEDB: &str = r#"{"resume": {"favorites": ["@world"], "mergelist": [["ebuild", "/", "dev-libs/foo-1.2", "merge"], ["ebuild", "/", "app-editors/vim-9.1", "merge"]]}}"#;

#[test]
fn resume_shows_the_list_and_runs_the_chosen_option() {
    let e = Env::new();
    e.tool("emerge", "exit 0");
    let ctx = e.ctx();
    assert_eq!(maint::cmd_resume(&ctx, false, false, &mut answers(&[])).unwrap(), 0, "nothing to resume");
    std::fs::write(e.p("mtimedb"), MTIMEDB).unwrap();
    std::fs::write(e.p("emerge.log"), "1:  >>> emerge (1 of 2) dev-libs/foo-1.2 to /\n").unwrap();
    assert_eq!(maint::cmd_resume(&ctx, false, true, &mut answers(&[])).unwrap(), 0);
    assert!(e.calls().is_empty(), "--list runs nothing");
    // declined
    assert_eq!(maint::cmd_resume(&ctx, false, false, &mut answers(&[""])).unwrap(), 4);
    assert!(e.calls().is_empty());
    // option 2: skip the failed package
    let mut s = answers(&["2"]);
    assert_eq!(maint::cmd_resume(&ctx, false, false, &mut s).unwrap(), 0);
    assert_eq!(e.calls(), ["emerge --resume --skipfirst --ask"]);
    let a = e.actions();
    assert_eq!((a.len(), a[0].exit, a[1].exit), (2, 4, 0));
    assert!(a[1].detail.contains("next dev-libs/foo-1.2"));
}

#[test]
fn fetch_downloads_first_then_builds_with_downloads_disabled() {
    let e = Env::new();
    e.tool("emerge", "case \"$*\" in *--fetchonly*) exit 0;; esac\n[ \"$FETCHCOMMAND\" = /bin/false ] || exit 9\nexit 0");
    let ctx = e.ctx();
    assert_eq!(maint::cmd_fetch(&ctx, &["app-editors/vim".into()], false, true, &mut answers(&[])).unwrap(), 0);
    let c = e.calls();
    assert_eq!(c.len(), 2, "{c:?}");
    assert!(c[0].contains("--fetchonly") && c[0].contains("--autounmask-write=n") && c[0].ends_with("app-editors/vim"));
    assert!(c[1].contains("--ask") && !c[1].contains("--fetchonly"));
    let w = maint::fetch_workflow(&ctx, &[], true, false);
    assert_eq!(w.steps.len(), 1);
    assert!(w.steps[0].arguments.ends_with(&["--newuse".to_string(), "@world".to_string()]));
    assert_eq!(e.actions()[0].command, "fetch --build");
}

#[test]
fn overlay_enable_syncs_it_and_disable_warns_about_installed_packages() {
    let e = Env::new();
    e.tool("eselect", "exit 0");
    e.tool("emaint", "echo 'Action: sync for repo: guru, returned code = 0'");
    let ctx = e.ctx();
    assert_eq!(maint::cmd_overlay_enable(&ctx, &["guru".into()], &mut answers(&[])).unwrap(), 0);
    assert_eq!(e.calls(), ["eselect repository enable guru", "emaint sync -r guru"]);
    std::fs::remove_file(e.p("calls")).unwrap();
    e.installed("gui-apps/thing-1", "", "", "guru");
    assert_eq!(maint::cmd_overlay_disable(&ctx, &["guru".into()], false, &mut answers(&["n"])).unwrap(), 4);
    assert!(e.calls().is_empty(), "declined: nothing run");
    assert_eq!(maint::cmd_overlay_disable(&ctx, &["guru".into()], true, &mut answers(&["y"])).unwrap(), 0);
    assert_eq!(e.calls(), ["eselect repository remove guru"]);
    let a: Vec<String> = e.actions().iter().map(|a| format!("{} {}", a.command, a.exit)).collect();
    assert_eq!(a, ["overlay enable 0", "overlay disable 4", "overlay remove 0"]);
}

#[test]
fn use_shows_flags_and_writes_a_revertible_block() {
    let e = Env::new();
    e.installed("app-editors/vim-9.1", "acl +crypt python", "crypt", "gentoo");
    std::fs::write(e.p("repos/gentoo/profiles/use.desc"), "acl - Add support for Access Control Lists\npython - Add Python support\n").unwrap();
    e.tool("emerge", "exit 0");
    let ctx = e.ctx();
    assert_eq!(maint::cmd_use(&ctx, "app-editors/vim", &[], false, &mut answers(&[])).unwrap(), 0);
    let (flags, installed) = maint::flags_of(&ctx, "app-editors/vim").unwrap();
    assert!(installed);
    let crypt = flags.iter().find(|f| f.name == "crypt").unwrap();
    assert!(crypt.default_on && crypt.installed_on == Some(true));
    assert_eq!(flags.iter().find(|f| f.name == "acl").unwrap().description, "Add support for Access Control Lists");
    // unknown flag refused
    assert!(maint::cmd_use(&ctx, "app-editors/vim", &["+nope".into()], false, &mut answers(&[])).is_err());
    // write, decline the rebuild
    let mut s = answers(&["y", "n"]);
    assert_eq!(maint::cmd_use(&ctx, "app-editors/vim", &["+python".into(), "-crypt".into()], false, &mut s).unwrap(), 0);
    let block = std::fs::read_to_string(e.p("etc/portage/package.use/port-autounmask")).unwrap();
    assert!(block.contains("app-editors/vim python -crypt") && block.contains("# >>> port autounmask"));
    assert!(e.calls().is_empty(), "rebuild declined");
    let j = port_cli::workflow::config_journal::load(&port_cli::commands::change_journal(&ctx));
    assert_eq!((j[0].kind.as_str(), j[0].cp.as_str()), ("use", "app-editors/vim"));
    // the same again is a no-op
    assert_eq!(maint::cmd_use(&ctx, "app-editors/vim", &["python".into(), "-crypt".into()], false, &mut answers(&[])).unwrap(), 0);
    // rebuild accepted
    assert_eq!(maint::cmd_use(&ctx, "app-editors/vim", &["-acl".into()], false, &mut answers(&["y", "y"])).unwrap(), 0);
    assert_eq!(e.calls(), ["emerge --ask --oneshot --newuse --verbose app-editors/vim"]);
}

#[test]
fn cpuflags_compares_with_the_current_value_and_edits_nothing() {
    let e = Env::new();
    e.tool("cpuid2cpuflags", "echo 'CPU_FLAGS_X86: aes avx avx2 sse4_2'");
    e.tool("portageq", "echo \"CPU_FLAGS_X86='aes sse4_2 3dnow'\"");
    let ctx = e.ctx();
    let before: Vec<_> = std::fs::read_dir(e.p("etc/portage")).unwrap().collect();
    assert_eq!(maint::cmd_cpuflags(&ctx).unwrap(), 0);
    assert_eq!(std::fs::read_dir(e.p("etc/portage")).unwrap().count(), before.len());
    assert_eq!(e.actions()[0].detail, "CPU_FLAGS_X86: 4 suggested, 2 missing");
}

#[test]
fn cli_shapes() {
    use port_cli::cli::{Cli, Command, OverlayAction};
    let p = |a: &[&str]| <Cli as clap::Parser>::try_parse_from(std::iter::once("port").chain(a.iter().copied())).unwrap().command.unwrap();
    match p(&["use", "vim", "+python", "-X"]) {
        Command::Use { package, changes, .. } => assert_eq!((package.as_str(), changes), ("vim", vec!["+python".to_string(), "-X".to_string()])),
        c => panic!("{c:?}"),
    }
    assert!(matches!(p(&["overlay", "disable", "guru", "--remove"]), Command::Overlay { action: OverlayAction::Disable { remove: true, .. } }));
    assert!(matches!(p(&["resume", "--skipfirst"]), Command::Resume { skipfirst: true, list: false }));
    assert!(matches!(p(&["fetch", "--world", "--build"]), Command::Fetch { world: true, build: true, .. }));
    assert!(<Cli as clap::Parser>::try_parse_from(["port", "fetch", "--world", "vim"]).is_err());
}

#[test]
fn use_for_a_package_that_is_not_installed_combines_defaults_global_use_and_package_use() {
    let e = Env::new();
    let xml = e.p("eix.xml");
    std::fs::write(&xml, r#"<?xml version="1.0"?><eixdump version="16"><category name="app-editors"><package name="vim"><description>V</description><version id="9.2" EAPI="8"><iuse>X acl nls wayland</iuse><iuse default="1">sound</iuse></version></package></category></eixdump>"#).unwrap();
    e.tool("eix", &format!("/bin/cat '{}'", xml.display()));
    e.tool("portageq", "echo \"USE='X acl -sound amd64'\"");
    std::fs::create_dir_all(e.p("etc/portage/package.use")).unwrap();
    std::fs::write(e.p("etc/portage/package.use/mine"), "app-editors/vim wayland -acl\n").unwrap();
    let (flags, installed) = maint::flags_of(&e.ctx(), "app-editors/vim").unwrap();
    assert!(!installed);
    let w = |n: &str| flags.iter().find(|f| f.name == n).unwrap().would_on;
    assert_eq!(w("X"), Some(true), "global USE");
    assert_eq!(w("acl"), Some(false), "package.use beats global USE");
    assert_eq!(w("wayland"), Some(true), "package.use");
    assert_eq!(w("sound"), Some(false), "global -sound beats the ebuild default");
    assert_eq!(w("nls"), Some(false));
}

#[test]
fn install_menu_asks_for_the_binary_package_policy() {
    use port_cli::config::BinpkgMode;
    let mut s = answers(&["", "3", "x", "5"]);
    assert_eq!(port_cli::commands::ask_binpkg(&mut s, BinpkgMode::Local).unwrap(), BinpkgMode::Local, "Enter keeps the current one");
    assert_eq!(port_cli::commands::ask_binpkg(&mut s, BinpkgMode::Inherit).unwrap(), BinpkgMode::Remote);
    assert_eq!(port_cli::commands::ask_binpkg(&mut s, BinpkgMode::Inherit).unwrap(), BinpkgMode::RemoteOnly, "a wrong answer asks again");
    assert!(s.1.iter().any(|l| l.contains("--usepkgonly") && l.contains("no compiling")));
    assert!(s.1.iter().any(|l| l.contains("<- current")));
}

#[test]
fn security_update_updates_only_installed_named_packages() {
    let e = Env::new();
    e.installed("dev-libs/openssl-3.0.1", "", "", "gentoo");
    e.installed("net-misc/curl-8.0.0", "", "", "gentoo");
    e.tool(
        "glsa-check",
        "echo '202401-01 [A] OpenSSL: Multiple ( dev-libs/openssl )'\necho '202402-07 [N] cURL, libcurl: x ( net-misc/curl net-misc/notinstalled )'\necho 'not an advisory ( evil/thing )'",
    );
    e.tool("emerge", "exit 0");
    let ctx = e.ctx();
    assert_eq!(port_cli::extras::cmd_security(&ctx, false).unwrap(), 1, "listing alone runs no emerge");
    assert!(e.calls().iter().all(|c| !c.starts_with("emerge")));
    assert_eq!(port_cli::extras::cmd_security(&ctx, true).unwrap(), 0);
    let c: Vec<String> = e.calls().into_iter().filter(|c| c.starts_with("emerge")).collect();
    assert_eq!(c, ["emerge --ask --verbose --update --oneshot --quiet-build=y dev-libs/openssl net-misc/curl"]);
    assert_eq!(e.actions().last().unwrap().command, "security --update");
    // a user gets the sudo hint, not an emerge
    let user = Ctx { euid: 1000, ..e.ctx() };
    assert!(port_cli::extras::cmd_security(&user, true).unwrap_err().to_string().contains("security --update"));
    assert_eq!(port_cli::extras::glsa_packages("202401-01 [N] x ( c/d a/b ; $(x) )\nheader ( e/f )"), ["a/b", "c/d"]);
}

#[test]
fn fetch_schedule_is_text_only() {
    let s = maint::fetch_schedule("/usr/bin/port");
    assert!(s.contains("ExecStart=-/usr/bin/port --no-tui sync\nExecStart=/usr/bin/port --no-tui fetch --world\n"), "{s}");
    assert!(s.contains("OnCalendar=") && s.contains("Persistent=true"));
    let cron: Vec<&str> = s.lines().filter(|l| l.starts_with("0 3 * * * ")).collect();
    assert_eq!(cron.len(), 1);
    assert!(cron[0].contains("fetch --world </dev/null"), "cron must not wait on stdin");
}

#[test]
fn rollback_installs_an_older_build_from_pkgdir() {
    let e = Env::new();
    e.installed("app-editors/vim-9.1.0", "", "", "gentoo");
    e.installed("app-misc/foo-1", "", "", "gentoo");
    e.installed("dev-libs/foo-2", "", "", "gentoo");
    let pkgdir = e.p("binpkgs");
    std::fs::create_dir_all(&pkgdir).unwrap();
    std::fs::write(
        pkgdir.join("Packages"),
        "ARCH: amd64\nVERSION: 0\n\nBUILD_ID: 1\nBUILD_TIME: 1700000000\nCPV: app-editors/vim-9.0.2\nSIZE: 1048576\n\n\
         BUILD_ID: 2\nBUILD_TIME: 1700100000\nCPV: app-editors/vim-9.0.2\nSIZE: 2097152\n\n\
         BUILD_ID: 1\nBUILD_TIME: 1710000000\nCPV: app-editors/vim-9.1.0\nSIZE: 1\n\n\
         BUILD_ID: 1\nBUILD_TIME: 1690000000\nCPV: app-editors/vim-8.2.1-r1\nSIZE: 1\n\n\
         BUILD_ID: 1\nBUILD_TIME: 1710000000\nCPV: app-editors/vim-core-9.0\nSIZE: 1\n",
    )
    .unwrap();
    let b = maint::binpkg_builds(&pkgdir, "app-editors/vim");
    assert_eq!(b.iter().map(|x| (x.version.as_str(), x.build_time)).collect::<Vec<_>>(), [("9.1.0", 1710000000), ("9.0.2", 1700100000), ("8.2.1-r1", 1690000000)], "newest build per version, other packages out");
    e.tool("portageq", &format!("echo '{}'", pkgdir.display()));
    e.tool("emerge", "exit 0");
    let ctx = e.ctx();
    // Enter cancels; the installed 9.1.0 is not offered, so 1 is 9.0.2
    assert_eq!(maint::cmd_rollback(&ctx, "vim", &mut answers(&[""])).unwrap(), 0);
    assert!(e.calls().iter().all(|c| !c.starts_with("emerge")));
    assert_eq!(maint::cmd_rollback(&ctx, "vim", &mut answers(&["1"])).unwrap(), 0);
    let c: Vec<String> = e.calls().into_iter().filter(|c| c.starts_with("emerge")).collect();
    assert_eq!(c, ["emerge --ask --verbose --usepkgonly --oneshot =app-editors/vim-9.0.2"]);
    assert_eq!(e.actions().last().map(|a| (a.command.as_str(), a.detail.as_str())), Some(("rollback", "app-editors/vim-9.0.2")));
    assert!(maint::cmd_rollback(&ctx, "foo", &mut answers(&[])).unwrap_err().to_string().contains("ambiguous"));
    assert!(maint::cmd_rollback(&ctx, "nano", &mut answers(&[])).unwrap_err().to_string().contains("not installed"));
    assert_eq!(maint::cmd_rollback(&ctx, "app-misc/foo", &mut answers(&[])).unwrap(), 1, "no binary package: says so");
    let user = Ctx { euid: 1000, ..e.ctx() };
    assert!(maint::cmd_rollback(&user, "vim", &mut answers(&["1"])).unwrap_err().to_string().contains("rollback"));
}
