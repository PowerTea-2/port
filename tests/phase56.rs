//! Phase 5 (user patches) and Phase 6 (variant builds) against fake tools. Never the real
//! /etc/portage, vdb, PKGDIR or state dir.
mod common;
use common::*;
use port_cli::commands::Ctx;
use port_cli::config::Config;
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use port_cli::workflow::config_journal;
use port_cli::{patches, variants};
use std::collections::VecDeque;
use std::path::PathBuf;

struct Script(VecDeque<&'static str>, Vec<String>);
impl Prompter for Script {
    fn ask(&mut self, q: &str) -> std::io::Result<Option<String>> {
        self.1.push(q.into());
        Ok(self.0.pop_front().map(String::from))
    }
    fn say(&mut self, s: &str) {
        self.1.push(s.into());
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
        for x in ["bin", "etc/portage", "state", "repos"] {
            std::fs::create_dir_all(root.join(x)).unwrap();
        }
        let pkg = root.join("vdb/app-editors/vim-9.1");
        std::fs::create_dir_all(&pkg).unwrap();
        for (f, v) in [("SLOT", "0"), ("repository", "gentoo"), ("SIZE", "40000000"), ("IUSE", "X"), ("USE", "")] {
            std::fs::write(pkg.join(f), v).unwrap();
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
        cfg.paths.variants_dir = self.p("variants");
        cfg.paths.portage_tmpdir = self.p("tmp");
        cfg.output.save_session_logs = false;
        Ctx { cfg, exec: Executor::with_path(&self.p("bin")), euid: 0, no_tui: true }
    }
}

const FIX: &str = "Subject: build with gcc 16\n--- a/src/os_unix.c\n+++ b/src/os_unix.c\n@@ -10,3 +10,4 @@\n #include <stdio.h>\n+#include <string.h>\n int x;\n";

#[test]
fn patch_is_shown_confirmed_placed_journaled_and_removable() {
    let e = Env::new();
    e.tool("emerge", "exit 0");
    let ctx = e.ctx();
    let fix = e.p("fix gcc16.diff");
    std::fs::write(&fix, FIX).unwrap();
    std::fs::write(e.p("not-a-patch.txt"), "hello\n").unwrap();
    assert!(patches::cmd_patch_add(&ctx, "app-editors/vim", &e.p("not-a-patch.txt"), false, &mut answers(&[])).is_err());
    // declined: nothing written
    assert_eq!(patches::cmd_patch_add(&ctx, "app-editors/vim", &fix, false, &mut answers(&["n"])).unwrap(), 4);
    assert!(!e.p("etc/portage/patches").exists());
    // accepted, rebuild declined
    assert_eq!(patches::cmd_patch_add(&ctx, "app-editors/vim", &fix, false, &mut answers(&["y", "n"])).unwrap(), 0);
    let placed = e.p("etc/portage/patches/app-editors/vim/01-fix-gcc16.patch");
    let body = std::fs::read_to_string(&placed).unwrap();
    assert!(body.starts_with(patches::HEADER) && body.ends_with(FIX));
    let j = config_journal::load(&port_cli::commands::change_journal(&ctx));
    assert_eq!((j[0].kind.as_str(), j[0].cp.as_str()), ("patch", "app-editors/vim"));
    assert!(e.calls().is_empty(), "rebuild declined");
    // the same patch again: already in place
    assert_eq!(patches::cmd_patch_add(&ctx, "app-editors/vim", &fix, false, &mut answers(&[])).unwrap(), 0);
    // --this-version goes to vim-9.1/
    assert_eq!(patches::cmd_patch_add(&ctx, "app-editors/vim", &fix, true, &mut answers(&["y", "y"])).unwrap(), 0);
    assert!(e.p("etc/portage/patches/app-editors/vim-9.1/01-fix-gcc16.patch").exists());
    assert_eq!(e.calls(), ["emerge --ask --oneshot --verbose app-editors/vim"]);
    // a user's own patch is listed but never removed
    std::fs::write(e.p("etc/portage/patches/app-editors/vim/00-mine.patch"), FIX).unwrap();
    assert_eq!(patches::cmd_patch_list(&ctx).unwrap(), 0);
    assert_eq!(patches::cmd_patch_remove(&ctx, &j[0].id.to_string(), &mut answers(&["y"])).unwrap(), 0);
    assert!(!placed.exists());
    assert!(e.p("etc/portage/patches/app-editors/vim/00-mine.patch").exists());
    let j2 = config_journal::load(&port_cli::commands::change_journal(&ctx));
    assert_eq!(j2.len(), 1, "one port patch left (the --this-version one)");
    // patches never show up as missing autounmask entries
    assert!(port_cli::workflow::autounmask::list_entries(&e.p("etc/portage")).is_empty());
}

/// emerge that builds a real gpkg into $PKGDIR for --buildpkgonly (outer tar with
/// <pf>/image.tar holding image/usr/bin/<pn>, a script whose speed depends on $CFLAGS) and records
/// the environment.
fn fake_emerge(e: &Env) {
    e.tool(
        "emerge",
        &format!(
            r#"echo "env CFLAGS=$CFLAGS USE=$USE PKGDIR=$PKGDIR" >> '{calls}'
case "$*" in *--buildpkgonly*)
  for a; do last=$a; done; cpv=${{last#=}}; cpv=${{cpv%%:*}}; pf=${{cpv#*/}}; pn=${{pf%-*}}
  w=$(/bin/mktemp -d); /bin/mkdir -p "$w/image/usr/bin" "$w/$pf-1"
  case "$CFLAGS" in *-Os*) n=1;; *) n=20000;; esac
  printf '#!/bin/sh\ni=0; while [ $i -lt %s ]; do i=$((i+1)); done\necho %s\n' "$n" "$pn" > "$w/image/usr/bin/$pn"
  /bin/chmod 755 "$w/image/usr/bin/$pn"
  (cd "$w" && /bin/tar -cf "$pf-1/image.tar" image && /bin/mkdir -p "$PKGDIR/${{cpv%/*}}" && /bin/tar -cf "$PKGDIR/$cpv-1.gpkg.tar" "$pf-1")
  /bin/rm -rf "$w";;
esac
exit 0"#,
            calls = e.p("calls").display()
        ),
    );
    e.tool("portageq", "echo '-O2 -pipe'");
    write_script(&e.p("bin"), "tar", "exec /bin/tar \"$@\"");
}

fn specs() -> Vec<variants::Spec> {
    vec![variants::Spec::from_flags("fast", "-O3 -march=native", "").unwrap(), variants::Spec::from_flags("small", "-Os", "-X").unwrap()]
}

fn no_bench() -> variants::After {
    variants::After { no_bench: true, ..Default::default() }
}

#[test]
fn two_variants_build_pick_swap_and_drop() {
    let e = Env::new();
    fake_emerge(&e);
    let ctx = e.ctx();
    // declined: nothing built
    assert_eq!(variants::cmd_variant(&ctx, "app-editors/vim", Some(specs()), &no_bench(), &mut answers(&["n"])).unwrap(), 4);
    assert!(!e.calls().iter().any(|c| c.starts_with("emerge")));
    assert_eq!(variants::cmd_variant(&ctx, "app-editors/vim", Some(specs()), &no_bench(), &mut answers(&["y"])).unwrap(), 0);
    let c = e.calls();
    let builds: Vec<&String> = c.iter().filter(|l| l.starts_with("emerge")).collect();
    assert_eq!(builds.len(), 2);
    assert!(builds[0].contains("--buildpkgonly --oneshot --nodeps --usepkg=n --getbinpkg=n") && builds[0].ends_with("=app-editors/vim-9.1:0::gentoo"));
    assert!(c.iter().any(|l| l.contains("CFLAGS=-O2 -pipe -O3 -march=native") && l.contains("variants/app-editors/vim/fast")));
    assert!(c.iter().any(|l| l.contains("CFLAGS=-O2 -pipe -Os USE=-X") && l.contains("variants/app-editors/vim/small")));
    let l = variants::list(&e.p("variants"));
    assert_eq!(l.iter().map(|x| x.variant.name.as_str()).collect::<Vec<_>>(), ["fast", "small"]);
    assert!(l.iter().all(|x| !x.picked && x.bytes > 0));
    assert_eq!(variants::cmd_list(&ctx).unwrap(), 0);

    std::fs::remove_file(e.p("calls")).unwrap();
    assert_eq!(variants::cmd_pick(&ctx, "vim", "fast", &mut answers(&[])).unwrap(), 0);
    let c = e.calls();
    assert!(c.iter().any(|l| l == "emerge --ask --usepkgonly --buildpkg=n --oneshot --nodeps --getbinpkg=n =app-editors/vim-9.1"), "{c:?}");
    assert!(c.iter().any(|l| l.contains("PKGDIR=") && l.ends_with("variants/app-editors/vim/fast")));
    assert!(variants::list(&e.p("variants")).iter().find(|x| x.variant.name == "fast").unwrap().picked);
    // swap
    assert_eq!(variants::cmd_pick(&ctx, "app-editors/vim", "small", &mut answers(&[])).unwrap(), 0);
    let picked: Vec<String> = variants::list(&e.p("variants")).into_iter().filter(|x| x.picked).map(|x| x.variant.name).collect();
    assert_eq!(picked, ["small"]);
    assert!(variants::cmd_pick(&ctx, "vim", "nope", &mut answers(&[])).is_err());
    // drop removes the unpicked variant only
    assert_eq!(variants::cmd_drop(&ctx, "vim", None, &mut answers(&["y"])).unwrap(), 0);
    let left: Vec<String> = variants::list(&e.p("variants")).into_iter().map(|x| x.variant.name).collect();
    assert_eq!(left, ["small"]);
    assert!(!e.p("variants/app-editors/vim/fast").exists());
    // dropping the last one cleans up the package directory
    assert_eq!(variants::cmd_drop(&ctx, "vim", Some("small"), &mut answers(&["y"])).unwrap(), 0);
    assert!(!e.p("variants/app-editors/vim").exists());
    let acts: Vec<String> = port_cli::workflow::actions::load(&port_cli::workflow::actions::path_in(&e.p("state"))).into_iter().map(|a| format!("{} {}", a.command, a.exit)).collect();
    assert_eq!(acts, ["variant build 4", "variant build 0", "variant pick 0", "variant pick 0", "variant drop 0", "variant drop 0"]);
}

#[test]
fn variants_are_benchmarked_and_the_chosen_one_is_kept() {
    let e = Env::new();
    fake_emerge(&e);
    let ctx = e.ctx();
    let after = variants::After { runs: Some(5), ..Default::default() };
    // build both, compare, keep "small": it is installed and "fast" is deleted
    assert_eq!(variants::cmd_variant(&ctx, "vim", Some(specs()), &after, &mut answers(&["y", "small"])).unwrap(), 0);
    let ms = variants::measure(&ctx, "app-editors/vim", &after).unwrap_or_default();
    assert!(ms.is_empty() || ms.len() == 1, "only the kept variant is left");
    let left = variants::list(&e.p("variants"));
    assert_eq!(left.len(), 1);
    assert!(left[0].picked && left[0].variant.name == "small");
    assert!(e.calls().iter().any(|l| l.contains("--usepkgonly") ));
}

#[test]
fn measurement_reads_size_startup_cpu_and_ram() {
    let e = Env::new();
    fake_emerge(&e);
    let ctx = e.ctx();
    assert_eq!(variants::cmd_variant(&ctx, "vim", Some(specs()), &no_bench(), &mut answers(&["y"])).unwrap(), 0);
    let after = variants::After { runs: Some(5), ..Default::default() };
    let ms = variants::measure(&ctx, "app-editors/vim", &after).unwrap();
    assert_eq!(ms.len(), 2);
    for m in &ms {
        assert!(m.note.is_none(), "{m:?}");
        assert!(m.binpkg_bytes > 0 && m.installed_bytes > 0);
        assert_eq!(m.command.as_deref(), Some("/usr/bin/vim --version"));
        assert_eq!(m.runs, 5);
        assert!(m.startup_ms_median.unwrap() > 0.0 && m.max_rss_kib.unwrap() > 0);
    }
    let fast = ms.iter().find(|m| m.name == "fast").unwrap();
    let small = ms.iter().find(|m| m.name == "small").unwrap();
    assert!(small.startup_ms_median < fast.startup_ms_median, "the -Os fake loops less: {small:?} vs {fast:?}");
    let t = variants::render_table(&ms);
    assert!(t.contains("startup (median)") && t.contains("peak RAM") && t.contains("◀"), "{t}");
    assert!(!e.p("variants/app-editors/vim/.bench").exists(), "temporary unpack removed");
    // a custom command must name one of the package's own programs
    let bad = variants::measure(&ctx, "app-editors/vim", &variants::After { bench_cmd: Some("ls -l".into()), runs: Some(1), ..Default::default() }).unwrap();
    assert!(bad[0].note.as_deref().unwrap().contains("not a program of this package"));
    // decide later: nothing installed, both kept
    assert_eq!(variants::compare_and_choose(&ctx, "app-editors/vim", &after, &mut answers(&[""])).unwrap(), 0);
    assert_eq!(variants::list(&e.p("variants")).len(), 2);
}

#[test]
fn variant_cli_shapes() {
    use port_cli::cli::{Cli, Command, VariantAction};
    let p = |a: &[&str]| <Cli as clap::Parser>::try_parse_from(std::iter::once("port").chain(a.iter().copied())).unwrap().command.unwrap();
    match p(&["variant", "vim", "--a", "-O3 -march=native", "--b", "-Os", "--b-use", "-X"]) {
        Command::Variant(v) => {
            assert_eq!(v.package.as_deref(), Some("vim"));
            assert_eq!((v.a.as_deref(), v.b.as_deref(), v.b_use.as_deref()), (Some("-O3 -march=native"), Some("-Os"), Some("-X")));
            assert_eq!((v.a_name.as_str(), v.b_name.as_str()), ("a", "b"));
        }
        c => panic!("{c:?}"),
    }
    assert!(matches!(p(&["variant", "pick", "vim", "a"]), Command::Variant(v) if v.action == Some(VariantAction::Pick { package: "vim".into(), name: "a".into() })));
    assert!(matches!(p(&["variant", "drop", "vim"]), Command::Variant(v) if v.action == Some(VariantAction::Drop { package: "vim".into(), name: None })));
    assert!(matches!(p(&["patch", "add", "vim", "fix.patch", "--this-version"]), Command::Patch { .. }));
}

#[test]
fn variant_chooser_has_no_rebuild_question_and_enter_moves_on() {
    let e = Env::new();
    fake_emerge(&e);
    let ctx = e.ctx();
    let t = port_cli::workflow::rebuild::Target { cat_pn: "sys-apps/which".into(), version: "2.23".into(), slot: "0".into(), repo: "gentoo".into() };
    // exactly the answers from the first real run: variant A, then b with Enter on the last steps
    // a GCC that accepts -march=native, like the author's machine
    write_script(&e.p("bin"), "cc", "case \"$*\" in *--version*) echo 'cc (Gentoo 16.1.0) 16.1.0'; echo 'Copyright (C) 2026 Free Software Foundation, Inc.';; esac\nexit 0");
    e.tool("portageq", "case \"$*\" in *CC*) echo cc;; *) echo '-O2 -pipe';; esac");
    let mut s = answers(&["A", "4", "2", "2", "-fno-plt", "", "", "2", "1", "1", "", ""]);
    let specs = variants::wizard_specs(&ctx, &t, &mut s).unwrap().expect("not cancelled");
    assert_eq!(specs.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["A", "b"]);
    assert!(specs[0].describe.contains("-Ofast") && specs[0].describe.contains("-fno-plt"));
    assert!(specs[1].describe.contains("-O2"));
    assert!(!s.1.iter().any(|q| q.contains("Rebuild with these flags")), "{:?}", s.1);
    assert!(s.1.iter().any(|q| q.contains("Flags for variant b of sys-apps/which-2.23")));
    assert!(s.0.is_empty(), "every answer was used");
}
