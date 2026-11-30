mod common;
use common::*;
use port_cli::commands::{cmd_rebuild, Ctx};
use port_cli::config::Config;
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use port_cli::workflow::journal;
use port_cli::workflow::rebuild::{Mode, Override, Var};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

struct Script(VecDeque<String>);
impl Prompter for Script {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(self.0.pop_front())
    }
    fn say(&mut self, _: &str) {}
}
fn answers(a: &[&str]) -> Script {
    Script(a.iter().map(|s| s.to_string()).collect())
}

struct Env {
    _d: tempfile::TempDir,
    bin: PathBuf,
    root: PathBuf,
}
impl Env {
    fn path(&self, n: &str) -> PathBuf {
        self.root.join(n)
    }
    fn ctx(&self) -> Ctx {
        let mut cfg = Config::default();
        cfg.paths.vdb = self.path("vdb");
        cfg.paths.etc_dir = self.path("etc");
        cfg.paths.state_dir = Some(self.path("state"));
        cfg.output.save_session_logs = false;
        Ctx { cfg, exec: Executor::with_path(&self.bin), euid: 0, no_tui: true }
    }
}

fn install_pkg(vdb: &Path, cat: &str, pf: &str, slot: &str, repo: &str) {
    let d = vdb.join(cat).join(pf);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("SLOT"), format!("{slot}\n")).unwrap();
    std::fs::write(d.join("repository"), format!("{repo}\n")).unwrap();
}

/// `emerge_exit`: exit status of the mock emerge. `visible`: whether portageq finds the ebuild.
fn setup(emerge_exit: i32, visible: bool) -> Env {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(root.join("etc/portage")).unwrap();
    install_pkg(&root.join("vdb"), "media-libs", "mesa-24.1.0", "0", "gentoo");
    std::fs::write(root.join("world"), "media-libs/mesa\n").unwrap();
    std::fs::write(root.join("pretend.out"), "Calculating dependencies  ... done!\n[ebuild   R    ] media-libs/mesa-24.1.0:0::gentoo  USE=\"X\" 0 KiB\n").unwrap();
    let emerge_script = r##"case "$1" in --version) echo 'Portage 3.0.65 (python 3.12.3-final-0)'; exit 0;; esac
case "$1" in --info) echo "$@" > 'R/info.args'; /bin/cat 'R/info.out' 2>/dev/null; exit 0;; esac
if [ -f 'R/reject_flags' ]; then case " $* " in *" --usepkgonly=n "*) echo 'emerge: there are no ebuilds to satisfy "=media-libs/mesa-24.1.0".'; exit 1;; esac; fi
if [ -f 'R/reject_all' ]; then echo 'emerge: there are no ebuilds to satisfy "=media-libs/mesa-24.1.0".'; exit 1; fi
case " $* " in *" --pretend "*) echo "$@" > 'R/pretend.args'; echo "LC_ALL=$LC_ALL" > 'R/pretend.env'; /bin/cat 'R/pretend.out'; exit 0;; esac
echo "$FEATURES" > 'R/features.in'
case " $* $FEATURES " in *" --buildpkg=n "*|*"-buildpkg"*) ;; *) echo wrote > 'R/pkgdir.write';; esac
echo "$@" > 'R/emerge.args'
{ echo "CFLAGS=$CFLAGS"; echo "CXXFLAGS=$CXXFLAGS"; echo "LDFLAGS=$LDFLAGS"; echo "FFLAGS=$FFLAGS"; echo "FCFLAGS=$FCFLAGS"; echo "RUSTFLAGS=$RUSTFLAGS"; } > 'R/emerge.env'
exit CODE"##
        .replace("R/", &format!("{}/", root.display()))
        .replace("CODE", &emerge_exit.to_string());
    write_script(&bin, "emerge", &emerge_script);
    let best = if visible { "a=\"${3#=}\"; echo \"${a%%:*}\"" } else { "exit 1" };
    write_script(
        &bin,
        "portageq",
        &format!(
            "case \"$1\" in\n envvar) case \"$2\" in CFLAGS|CXXFLAGS) echo '-O2 -pipe';; LDFLAGS) echo '-Wl,-O1 -Wl,--as-needed';; FFLAGS|FCFLAGS) echo '-O2';; *) exit 1;; esac;;\n best_visible) {best};;\nesac"
        ),
    );
    Env { _d: d, bin, root }
}

fn ov(var: Var, mode: Mode, v: &str) -> Override {
    Override { var, mode, value: v.into() }
}
fn read(p: PathBuf) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn replace_all_variables_reaches_child_env_only() {
    let e = setup(0, true);
    assert!(std::env::var_os("CFLAGS").is_none());
    let o = vec![
        ov(Var::Cflags, Mode::Replace, "-O3 -march=native -pipe"),
        ov(Var::Cxxflags, Mode::Replace, "-O3 -pipe"),
        ov(Var::Ldflags, Mode::Replace, "-Wl,-O1"),
        ov(Var::Fflags, Mode::Replace, "-O3"),
        ov(Var::Fcflags, Mode::Replace, "-O3 -g0"),
    ];
    let code = cmd_rebuild(&e.ctx(), "media-libs/mesa", o, &mut answers(&["y"])).unwrap();
    assert_eq!(code, 0);
    let env = read(e.path("emerge.env"));
    for l in ["CFLAGS=-O3 -march=native -pipe", "CXXFLAGS=-O3 -pipe", "LDFLAGS=-Wl,-O1", "FFLAGS=-O3", "FCFLAGS=-O3 -g0"] {
        assert!(env.lines().any(|x| x == l), "{l}\n{env}");
    }
    for v in ["CFLAGS", "CXXFLAGS", "LDFLAGS", "FFLAGS", "FCFLAGS"] {
        assert!(std::env::var_os(v).is_none(), "{v} leaked into the parent environment");
    }
}

#[test]
fn append_uses_effective_value_from_portageq() {
    let e = setup(0, true);
    cmd_rebuild(
        &e.ctx(),
        "media-libs/mesa",
        vec![ov(Var::Cflags, Mode::Append, "-flto"), ov(Var::Ldflags, Mode::Append, "-flto")],
        &mut answers(&["y"]),
    )
    .unwrap();
    let env = read(e.path("emerge.env"));
    assert!(env.contains("CFLAGS=-O2 -pipe -flto\n"), "{env}");
    assert!(env.contains("LDFLAGS=-Wl,-O1 -Wl,--as-needed -flto\n"), "{env}");
    // untouched variables are not injected
    assert!(env.contains("CXXFLAGS=\n"), "{env}");
}

#[test]
fn only_supplied_variables_are_overridden() {
    let e = setup(0, true);
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Fcflags, Mode::Append, "-g0")], &mut answers(&["y"])).unwrap();
    let env = read(e.path("emerge.env"));
    assert!(env.contains("FCFLAGS=-O2 -g0\n"));
    assert!(env.contains("CFLAGS=\n") && env.contains("LDFLAGS=\n"));
}

#[test]
fn portage_arguments_are_exact_and_safe() {
    let e = setup(0, true);
    cmd_rebuild(&e.ctx(), "mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    let a = read(e.path("emerge.args"));
    let toks: Vec<&str> = a.split_whitespace().collect();
    for need in ["--oneshot", "--reinstall-atoms", "--ask", "--buildpkg=n", "--usepkg=n", "--usepkgonly=n", "--getbinpkg=n", "--getbinpkgonly=n"] {
        assert!(toks.contains(&need), "{need}: {a}");
    }
    for never in ["--unmerge", "-C", "--depclean", "--emptytree", "--deep", "-D", "--update", "-u", "--newuse", "@world", "--nodeps", "--ignore-default-opts"] {
        assert!(!toks.contains(&never), "{never}: {a}");
    }
    assert_eq!(*toks.last().unwrap(), "=media-libs/mesa-24.1.0:0::gentoo");
    let i = toks.iter().position(|t| *t == "--reinstall-atoms").unwrap();
    assert_eq!(toks[i + 1], "media-libs/mesa:0");
    assert!(read(e.path("world")) == "media-libs/mesa\n", "world untouched");
}

#[test]
fn exact_version_is_checked_and_never_upgraded() {
    let e = setup(0, false);
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("no visible ebuild for exactly media-libs/mesa-24.1.0"), "{err}");
    assert!(err.contains("will not rebuild a different version"));
    assert!(!e.path("emerge.args").exists(), "emerge must not run");
}

#[test]
fn not_installed_is_an_error() {
    let e = setup(0, true);
    let err = cmd_rebuild(&e.ctx(), "x-y/nothing", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("not installed"), "{err}");
    assert!(!e.path("emerge.args").exists());
}

#[test]
fn multiple_slots_require_explicit_choice() {
    let e = setup(0, true);
    install_pkg(&e.path("vdb"), "dev-lang", "python-3.11.9", "3.11", "gentoo");
    install_pkg(&e.path("vdb"), "dev-lang", "python-3.12.3", "3.12", "gentoo");
    // EOF on the prompt: nothing may be picked silently
    let r = cmd_rebuild(&e.ctx(), "dev-lang/python", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&[]));
    assert_eq!(r.unwrap(), 4);
    assert!(!e.path("emerge.args").exists());
    // explicit choice of the 2nd instance
    let r = cmd_rebuild(&e.ctx(), "dev-lang/python", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["2", "y"]));
    assert_eq!(r.unwrap(), 0);
    assert!(read(e.path("emerge.args")).contains("=dev-lang/python-3.12.3:3.12::gentoo"));
    // a specific atom needs no prompt
    let r = cmd_rebuild(&e.ctx(), "dev-lang/python:3.11", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"]));
    assert_eq!(r.unwrap(), 0);
    assert!(read(e.path("emerge.args")).contains("=dev-lang/python-3.11.9:3.11::gentoo"));
}

#[test]
fn append_without_portageq_is_an_error_not_empty_append() {
    let e = setup(0, true);
    std::fs::remove_file(e.bin.join("portageq")).unwrap();
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Append, "-flto")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("cannot append to CFLAGS") && err.contains("portageq"), "{err}");
    assert!(!e.path("emerge.args").exists());
    // replace still works without portageq
    assert_eq!(cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap(), 0);
}

#[test]
fn failing_portageq_query_is_reported() {
    let e = setup(0, true);
    write_script(&e.bin, "portageq", "echo boom >&2; exit 2");
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Append, "-flto")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("boom") || err.contains("exit 2") || err.contains("no visible"), "{err}");
}

#[test]
fn declining_confirmation_changes_nothing() {
    let e = setup(0, true);
    let r = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["n"]));
    assert_eq!(r.unwrap(), 4);
    assert!(!e.path("emerge.args").exists());
    assert!(journal::load(&journal::path_in(&e.path("state"))).is_empty());
}

#[test]
fn history_records_flags_success_and_times() {
    let e = setup(0, true);
    cmd_rebuild(
        &e.ctx(),
        "mesa",
        vec![ov(Var::Cflags, Mode::Append, "-flto"), ov(Var::Ldflags, Mode::Replace, "-Wl,-O1")],
        &mut answers(&["y"]),
    )
    .unwrap();
    let recs = journal::load(&journal::path_in(&e.path("state")));
    assert_eq!(recs.len(), 1);
    let r = &recs[0];
    assert_eq!((r.state.as_str(), r.exit), ("success", 0));
    assert_eq!(r.requested, "mesa");
    assert_eq!(r.installed_version, "24.1.0");
    assert_eq!(r.slot, "0");
    assert_eq!(r.atom, "=media-libs/mesa-24.1.0:0::gentoo");
    assert!(r.start > 0 && r.end >= r.start);
    assert_eq!(r.overrides.len(), 2);
    assert_eq!((r.overrides[0].var.as_str(), r.overrides[0].mode.as_str(), r.overrides[0].value.as_str()), ("CFLAGS", "append", "-flto"));
    assert_eq!((r.overrides[1].mode.as_str(), r.overrides[1].value.as_str()), ("replace", "-Wl,-O1"));
    let text = journal::render(&recs, 10);
    assert!(text.contains("SUCCESS") && text.contains("CFLAGS [append] -flto"));
}

#[test]
fn failed_build_is_recorded_as_failed_with_exit_code() {
    let e = setup(3, true);
    let code = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    assert_eq!(code, 3);
    let r = &journal::load(&journal::path_in(&e.path("state")))[0];
    assert_eq!((r.state.as_str(), r.exit), ("failed", 3));
}

#[test]
fn needs_root() {
    let e = setup(0, true);
    let mut ctx = e.ctx();
    ctx.euid = 1000;
    let err = cmd_rebuild(&ctx, "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("sudo port rebuild"), "{err}");
}

#[test]
fn interactive_mode_needs_a_terminal() {
    let e = setup(0, true);
    // no flags + non-tty stdin (test harness) => clear error, no emerge
    let r = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![], &mut answers(&["y"]));
    if !(std::io::IsTerminal::is_terminal(&std::io::stdin()) && std::io::IsTerminal::is_terminal(&std::io::stdout())) {
        assert!(r.unwrap_err().to_string().contains("interactive chooser"));
        assert!(!e.path("emerge.args").exists());
    }
}

#[test]
fn toolchain_probe_gates_options() {
    use port_cli::backend::portageq::{probe, Compiler};
    let d = tempfile::tempdir().unwrap();
    write_script(d.path(), "cc", "case \"$1\" in --version) echo 'clang version 18.1.0';; -march=native) exit 0;; *) exit 1;; esac");
    let t = probe(&Executor::with_path(d.path()));
    assert_eq!(t.compiler, Compiler::Clang);
    assert!(t.march_native && t.thin_lto_supported());
    write_script(d.path(), "cc", "case \"$1\" in --version) echo 'gcc (Gentoo 14) 14.2.0';; -march=native) exit 1;; -mcpu=native) exit 0;; *) exit 1;; esac");
    let t = probe(&Executor::with_path(d.path()));
    assert_eq!(t.compiler, Compiler::Gcc);
    assert_eq!(t.cpu_flag(), Some("-mcpu=native"));
    assert!(!t.thin_lto_supported());
    let empty = tempfile::tempdir().unwrap();
    let t = probe(&Executor::with_path(empty.path()));
    assert_eq!(t.compiler, Compiler::Unknown);
    assert!(t.cpu_flag().is_none());
}

#[test]
fn falls_back_to_the_atom_portage_confirms_and_checks_the_version() {
    let e = setup(0, true);
    write_script(
        &e.bin,
        "portageq",
        "case \"$1\" in\n best_visible) case \"$3\" in *::*|*:0) exit 1;; =media-libs/mesa-24.1.0) echo media-libs/mesa-24.1.0;; esac;;\nesac",
    );
    let r = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"]));
    assert_eq!(r.unwrap(), 0);
    let a = read(e.path("emerge.args"));
    assert_eq!(a.split_whitespace().last().unwrap(), "=media-libs/mesa-24.1.0");
    let toks: Vec<&str> = a.split_whitespace().collect();
    let i = toks.iter().position(|t| *t == "--reinstall-atoms").unwrap();
    assert_eq!(toks[i + 1], "media-libs/mesa");
}

#[test]
fn a_different_version_from_portageq_is_never_accepted() {
    let e = setup(0, true);
    write_script(&e.bin, "portageq", "case \"$1\" in best_visible) echo media-libs/mesa-25.0.0;; esac");
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("mesa-25.0.0") && err.contains("will not rebuild a different version"), "{err}");
    assert!(!e.path("emerge.args").exists());
}

#[test]
fn retries_less_qualified_atom_when_emerge_has_no_ebuild() {
    let e = setup(0, true);
    let calls = e.path("calls");
    write_script(
        &e.bin,
        "emerge",
        &format!(
            "case \"$1\" in --version) echo 'Portage 3.0.65 (python 3.12.3-final-0)'; exit 0;; esac\ncase \" $* \" in *\" --pretend \"*) for a in \"$@\"; do last=\"$a\"; done; case \"$last\" in *::*) echo 'emerge: there are no ebuilds to satisfy \"'$last'\".'; exit 1;; esac; echo '[ebuild   R    ] media-libs/mesa-24.1.0:0::gentoo'; exit 0;; esac\necho \"$@\" >> '{c}'\nfor a in \"$@\"; do last=\"$a\"; done\ncase \"$last\" in *::*) echo 'emerge: there are no ebuilds to satisfy \"'$last'\".'; exit 1;; esac\nexit 0",
            c = calls.display()
        ),
    );
    let r = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"]));
    assert_eq!(r.unwrap(), 0);
    let log = read(calls);
    let lines: Vec<&str> = log.lines().collect();
    // --pretend already found the atom Portage accepts, so the real run needs one attempt
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].ends_with("=media-libs/mesa-24.1.0:0"));
    assert!(lines.iter().all(|l| l.contains("24.1.0") && !l.contains("25.")), "version never changes");
    let rec = &journal::load(&journal::path_in(&e.path("state")))[0];
    assert_eq!(rec.state, "success");
    assert_eq!(rec.atom, "=media-libs/mesa-24.1.0:0");
}

#[test]
fn binary_defaults_are_neutralised_and_source_flags_added() {
    let e = setup(0, true);
    write_script(
        &e.bin,
        "portageq",
        "case \"$1\" in\n envvar) case \"$2\" in EMERGE_DEFAULT_OPTS) echo '--jobs=4 --usepkg -kv --getbinpkgonly=y --with-bdeps=y';; *) exit 1;; esac;;\n best_visible) a=\"${3#=}\"; echo \"${a%%:*}\";;\nesac",
    );
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    let a = read(e.path("emerge.args"));
    let toks: Vec<&str> = a.split_whitespace().collect();
    for need in ["--ignore-default-opts", "--jobs=4", "-v", "--with-bdeps=y"] {
        assert!(toks.contains(&need), "{need}: {a}");
    }
    for never in ["--usepkg", "-k", "-kv", "--getbinpkgonly=y"] {
        assert!(!toks.contains(&never), "{never}: {a}");
    }
    for need in ["--usepkg=n", "--usepkgonly=n", "--getbinpkg=n", "--getbinpkgonly=n", "--buildpkg=n"] {
        assert!(toks.contains(&need), "{need}: {a}");
    }
}

#[test]
fn verify_confirms_a_real_rebuild_and_catches_a_fake_one() {
    use port_cli::cli::VerifyArgs;
    use port_cli::commands::cmd_verify;
    let e = setup(0, true);
    let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    cmd_rebuild(&e.ctx(), "mesa", vec![ov(Var::Cflags, Mode::Append, "-flto")], &mut answers(&["y"])).unwrap();
    let dir = e.path("vdb/media-libs/mesa-24.1.0");
    assert!(e.path("state/history.jsonl").exists());
    // Not rebuilt yet according to the install record (no BUILD_TIME / stale flags): must NOT confirm.
    let a = VerifyArgs { package: "mesa".into(), include_interrupted: false };
    assert_eq!(cmd_verify(&e.ctx(), &a).unwrap(), 1);
    // Simulate what Portage writes after a real rebuild.
    std::fs::write(dir.join("BUILD_TIME"), format!("{}\n", before + 5)).unwrap();
    std::fs::write(dir.join("CFLAGS"), "-O2 -pipe -flto\n").unwrap();
    assert_eq!(cmd_verify(&e.ctx(), &a).unwrap(), 0);
    // Old build time => predates the rebuild.
    std::fs::write(dir.join("BUILD_TIME"), "1000\n").unwrap();
    assert_eq!(cmd_verify(&e.ctx(), &a).unwrap(), 1);
    // Unknown package.
    let n = VerifyArgs { package: "zzz/none".into(), include_interrupted: false };
    assert_eq!(cmd_verify(&e.ctx(), &n).unwrap(), 1);
}

fn ctx_args(e: &Env) -> String {
    read(e.path("emerge.args"))
}

#[test]
fn pretend_runs_once_with_stable_environment_and_same_flags() {
    let e = setup(0, true);
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    assert!(read(e.path("pretend.env")).contains("LC_ALL=C"));
    let p = read(e.path("pretend.args"));
    for need in ["--pretend", "--oneshot", "--color=n", "--nospinner", "--buildpkg=n", "--usepkgonly=n"] {
        assert!(p.split_whitespace().any(|t| t == need), "{need}: {p}");
    }
    assert!(!p.contains("--ask"));
}

#[test]
fn buildpkg_never_reaches_pkgdir_even_with_features_buildpkg() {
    let e = setup(0, true);
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    assert!(ctx_args(&e).contains("--buildpkg=n"));
    assert!(!e.path("pkgdir.write").exists(), "PKGDIR write attempted");
}

#[test]
fn unexpected_packages_need_an_explicit_yes() {
    let e = setup(0, true);
    std::fs::write(
        e.path("pretend.out"),
        "[ebuild   R    ] media-libs/mesa-24.1.0:0::gentoo\n[ebuild     U  ] dev-libs/zzz-2.0:0::gentoo [1.0]\n",
    )
    .unwrap();
    let r = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"]));
    assert_eq!(r.unwrap(), 4);
    assert!(!e.path("emerge.args").exists());
    let r = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["yes"]));
    assert_eq!(r.unwrap(), 0);
}

#[test]
fn unparseable_preview_aborts_with_parse_error_and_no_emerge() {
    use port_cli::errors::PortError;
    let e = setup(0, true);
    std::fs::write(e.path("pretend.out"), "[ebuild   R   media-libs/mesa-24.1.0").unwrap();
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err();
    assert!(matches!(err.downcast_ref::<PortError>(), Some(PortError::Parse(_))), "{err}");
    assert!(!e.path("emerge.args").exists());
}

#[test]
fn package_env_override_blocks_append_unless_effective_value_is_readable() {
    use port_cli::commands::cmd_rebuild_opts;
    let e = setup(0, true);
    std::fs::write(e.path("etc/portage/package.env"), "# comment\nmedia-libs/mesa  no-lto.conf\n").unwrap();
    // emerge --info yields nothing => fail closed
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Append, "-flto")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("package.env override") && err.contains("--trust-global"), "{err}");
    assert!(!e.path("emerge.args").exists());
    // effective value readable from emerge --info => used instead of the global one
    std::fs::write(e.path("info.out"), "Package settings:\nCFLAGS=\"-O1 -g0\"\nCXXFLAGS=\"-O1\"\n").unwrap();
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Append, "-flto")], &mut answers(&["y"])).unwrap();
    assert!(read(e.path("emerge.env")).contains("CFLAGS=-O1 -g0 -flto\n"));
    // explicit opt-in appends to the global value
    std::fs::write(e.path("info.out"), "").unwrap();
    cmd_rebuild_opts(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Append, "-flto")], true, &mut answers(&["y"])).unwrap();
    assert!(read(e.path("emerge.env")).contains("CFLAGS=-O2 -pipe -flto\n"));
}

#[test]
fn package_env_dir_form_and_versioned_atoms_are_detected() {
    use port_cli::backend::effective::package_env_hits;
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join("package.env.d")).unwrap();
    std::fs::write(d.path().join("package.env.d/x"), ">=media-libs/mesa-24 a.conf\nmedia-libs/mesa-extra b.conf\ndev-libs/other c.conf\n").unwrap();
    let h = package_env_hits(d.path(), "media-libs/mesa");
    assert_eq!(h.len(), 1, "{h:?}");
}

#[test]
fn config_files_are_untouched() {
    let e = setup(0, true);
    let f = e.path("etc/portage/make.conf");
    std::fs::write(&f, "CFLAGS=\"-O2\"\n").unwrap();
    let before = (std::fs::metadata(&f).unwrap().modified().unwrap(), read(f.clone()));
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    let after = (std::fs::metadata(&f).unwrap().modified().unwrap(), read(f.clone()));
    assert_eq!(before, after);
    let names: Vec<_> = std::fs::read_dir(e.path("etc/portage")).unwrap().flatten().collect();
    assert_eq!(names.len(), 1);
}

#[test]
fn recorded_flags_are_journaled_or_unavailable() {
    let e = setup(0, true);
    // legacy layout for CFLAGS, nothing for LDFLAGS
    std::fs::write(e.path("vdb/media-libs/mesa-24.1.0/CFLAGS"), "-O3 -pipe\n").unwrap();
    cmd_rebuild(
        &e.ctx(),
        "media-libs/mesa",
        vec![ov(Var::Cflags, Mode::Replace, "-O3 -pipe"), ov(Var::Ldflags, Mode::Replace, "-Wl,-O1")],
        &mut answers(&["y"]),
    )
    .unwrap();
    let r = &journal::load(&journal::path_in(&e.path("state")))[0];
    assert_eq!(r.recorded.len(), 2);
    assert_eq!((r.recorded[0].var.as_str(), r.recorded[0].recorded.as_str()), ("CFLAGS", "-O3 -pipe"));
    assert!(r.recorded[0].source.ends_with("mesa-24.1.0/CFLAGS"));
    assert_eq!(r.recorded[1].recorded, "unavailable");
    // GLEP 64 layout wins over the legacy file
    let d = e.path("vdb/media-libs/mesa-24.1.0");
    std::fs::create_dir_all(d.join("build-info")).unwrap();
    std::fs::write(d.join("build-info/CFLAGS"), "-O2 -g0\n").unwrap();
    let (src, v) = port_cli::backend::vdb::recorded_flag(&d, "CFLAGS").unwrap();
    assert_eq!(v, "-O2 -g0");
    assert!(src.ends_with("build-info/CFLAGS"));
}

#[test]
fn contradictory_replace_and_append_rejected_at_parse_time() {
    use clap::Parser;
    for v in ["cflags", "cxxflags", "ldflags", "fflags", "fcflags"] {
        let r = port_cli::cli::Cli::try_parse_from(["port", "rebuild", "x/y", &format!("--{v}"), "-O2", &format!("--append-{v}"), "-g"]);
        assert!(r.is_err(), "{v}");
    }
}

#[test]
fn not_installed_is_a_precondition_error() {
    use port_cli::errors::PortError;
    let e = setup(0, true);
    let err = cmd_rebuild(&e.ctx(), "x-y/nothing", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err();
    assert!(matches!(err.downcast_ref::<PortError>(), Some(PortError::Precondition(_))));
}

#[test]
fn falls_back_to_plain_source_build_when_portage_rejects_the_explicit_flags() {
    let e = setup(0, true);
    std::fs::write(e.path("reject_flags"), "").unwrap();
    assert_eq!(cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap(), 0);
    let real = ctx_args(&e);
    for f in ["--usepkg=n", "--usepkgonly=n", "--getbinpkg=n", "--getbinpkgonly=n", "--buildpkg=n"] {
        assert!(!real.split_whitespace().any(|t| t == f), "{f} must be absent in the fallback: {real}");
    }
    assert!(real.contains("--reinstall-atoms") && real.contains("--oneshot"), "{real}");
    assert_eq!(read(e.path("features.in")).trim(), "-buildpkg", "keeps the build out of PKGDIR");
    assert!(!e.path("pkgdir.write").exists());
}

#[test]
fn explicit_flags_stay_when_portage_accepts_them() {
    let e = setup(0, true);
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap();
    assert!(ctx_args(&e).contains("--usepkgonly=n"));
}

#[test]
fn failure_when_every_variant_is_rejected_lists_the_commands_and_the_next_step() {
    let e = setup(0, true);
    std::fs::write(e.path("reject_all"), "").unwrap();
    let err = cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Cflags, Mode::Replace, "-O3")], &mut answers(&["y"])).unwrap_err().to_string();
    assert!(err.contains("commands that Portage rejected") && err.contains("emerge -pv"), "{err}");
    assert!(err.contains("--usepkgonly=n"), "the first variant's command is listed: {err}");
    assert!(!e.path("emerge.args").exists());
}

#[test]
fn rustflags_reach_emerge_and_are_journaled_as_unverifiable() {
    let e = setup(0, true);
    cmd_rebuild(&e.ctx(), "media-libs/mesa", vec![ov(Var::Rustflags, Mode::Append, "-C target-cpu=native")], &mut answers(&["y"])).unwrap();
    assert!(read(e.path("emerge.env")).contains("RUSTFLAGS=-C target-cpu=native\n"));
    let r = &journal::load(&journal::path_in(&e.path("state")))[0];
    assert_eq!(r.overrides[0].var, "RUSTFLAGS");
    assert_eq!(r.recorded[0].recorded, "unavailable");
}

#[test]
fn rustflags_cli_flags_conflict_and_help_shows_examples() {
    use clap::{CommandFactory, Parser};
    assert!(port_cli::cli::Cli::try_parse_from(["port", "rebuild", "x/y", "--rustflags", "a", "--append-rustflags", "b"]).is_err());
    let ok = port_cli::cli::Cli::try_parse_from(["port", "rebuild", "x/y", "--append-rustflags=-C target-cpu=native"]).unwrap();
    let port_cli::cli::Command::Rebuild(a) = ok.command.unwrap() else { panic!() };
    assert_eq!(a.overrides().unwrap()[0].var, Var::Rustflags);
    let mut c = port_cli::cli::Cli::command();
    let help = c.find_subcommand_mut("rebuild").unwrap().render_long_help().to_string();
    for needle in ["EXAMPLES", "--append-cflags", "REPLACE the flags", "--append-rustflags", "--dry-run"] {
        assert!(help.contains(needle), "{needle}");
    }
}
