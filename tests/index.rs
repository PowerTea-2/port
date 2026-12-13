//! port's package index on a fixture system: a repository with a metadata cache, an overlay
//! without one (Portage's edb cache, else the ebuild), masks and keywords, the file round trip,
//! searches, and freshness.
mod common;
use common::*;
use port_cli::index::{self, rules, Freshness, Inputs, Loaded};
use port_cli::resolver::{PackageSource, SearchMode};
use std::path::{Path, PathBuf};

fn w(root: &Path, p: &str, t: &str) {
    let f = root.join(p);
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(f, t).unwrap();
}

fn md5(root: &Path, cpv: &str, kw: &str, slot: &str, desc: &str) {
    w(root, &format!("gentoo/metadata/md5-cache/{cpv}"), &format!("DESCRIPTION={desc}\nEAPI=8\nHOMEPAGE=https://x/{cpv}\nIUSE=+a b\nKEYWORDS={kw}\nSLOT={slot}\n_md5_=0\n"));
}

fn system() -> (tempfile::TempDir, Inputs) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    md5(r, "app-editors/vim-9.0.0", "amd64 ~arm64", "0", "Vim old");
    md5(r, "app-editors/vim-9.1.0", "amd64", "0", "Vim, an improved vi");
    md5(r, "app-editors/vim-9.2.0", "~amd64", "0", "Vim newest");
    md5(r, "app-editors/vim-core-9.1.0", "amd64", "0", "Vim core");
    md5(r, "dev-lang/python-3.12.4", "amd64", "3.12", "Python");
    md5(r, "dev-lang/python-3.13.0", "amd64", "3.13", "Python");
    md5(r, "dev-lang/python-3.14.0_beta1", "", "3.14", "Python");
    md5(r, "virtual/editor-0-r7", "amd64", "0", "Virtual for editor");
    w(r, "gentoo/profiles/package.mask", ">=dev-lang/python-3.13\n");
    // overlay without a cache: one ebuild Portage cached in edb, one only readable from the ebuild
    w(r, "overlay/gui-wm/hyprland/hyprland-0.50.0.ebuild", "EAPI=8\nKEYWORDS=\"~amd64\"\n");
    w(r, "overlay/gui-wm/hyprland/hyprland-0.51.0.ebuild", "EAPI=8\nDESCRIPTION=\"Dynamic tiling compositor\"\nHOMEPAGE=\"https://hypr.land\"\nKEYWORDS=\"~amd64\"\nSLOT=\"0\"\nIUSE=\"X +systemd\"\n");
    w(r, "overlay/gui-wm/hyprland/metadata.xml", "<pkgmetadata/>");
    w(r, "etc/portage/package.accept_keywords", "gui-wm/hyprland\n");
    w(r, "etc/portage/package.unmask", "=dev-lang/python-3.13.0\n");
    let edb = r.join("edb");
    let overlay = r.join("overlay");
    // Portage's generated cache for the overlay lives under edb/<location>
    w(&edb.join(overlay.strip_prefix("/").unwrap()), "gui-wm/hyprland-0.50.0", "DESCRIPTION=Dynamic tiling compositor (cached)\nKEYWORDS=~amd64\nSLOT=0\nIUSE=X\n");
    let inp = Inputs { portage_dir: r.join("etc/portage"), repos: vec![("gentoo".into(), r.join("gentoo")), ("hyproverlay".into(), overlay)], main_repo: "gentoo".into(), edb_dep: edb };
    (d, inp)
}

#[test]
fn builds_reads_and_searches() {
    let (d, inp) = system();
    let (h, pkgs) = index::build(&inp, "amd64", "amd64");
    let path: PathBuf = d.path().join("cache/index.bin");
    index::save(&path, &h, &pkgs).unwrap();
    let l = Loaded::open(&path).unwrap();
    assert_eq!(l.names().collect::<Vec<_>>(), ["app-editors/vim", "app-editors/vim-core", "dev-lang/python", "gui-wm/hyprland", "virtual/editor"]);
    let vim = l.candidate(l.find("app-editors/vim").unwrap()).unwrap();
    assert_eq!(vim.versions.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["9.0.0", "9.1.0", "9.2.0"]);
    assert_eq!(vim.description, "Vim newest", "description of the newest version");
    assert_eq!(vim.best_version().unwrap().id, "9.1.0", "~amd64 9.2.0 is not installable");
    assert_eq!(vim.versions[0].iuse, ["+a", "b"]);
    let py = l.get(l.find("dev-lang/python").unwrap()).unwrap();
    assert_eq!(py.versions.iter().map(|v| (v.id.as_str(), v.slot.as_str(), v.vis)).collect::<Vec<_>>(), [("3.12.4", "3.12", rules::VISIBLE), ("3.13.0", "3.13", rules::VISIBLE), ("3.14.0_beta1", "3.14", rules::MASKED)], "masked by the repository, one version unmasked");
    let hypr = l.candidate(l.find("gui-wm/hyprland").unwrap()).unwrap();
    assert_eq!(hypr.versions.iter().map(|v| (v.id.as_str(), v.repository.as_str(), v.visibility())).collect::<Vec<_>>(), [("0.50.0", "hyproverlay", port_cli::backend::eix::Visibility::Visible), ("0.51.0", "hyproverlay", port_cli::backend::eix::Visibility::Visible)]);
    assert_eq!(hypr.description, "Dynamic tiling compositor", "from the newest ebuild itself (no cache entry)");
    let names = |m| l.search("vim", m).unwrap().iter().map(|c| c.atom()).collect::<Vec<_>>();
    assert_eq!(names(SearchMode::Substring), ["app-editors/vim", "app-editors/vim-core"]);
    assert_eq!(names(SearchMode::Exact), ["app-editors/vim"]);
    assert_eq!(l.search("app-editors/vim", SearchMode::Atom).unwrap().len(), 1);
    assert_eq!(l.search("vom", SearchMode::Fuzzy(2)).unwrap().iter().map(|c| c.atom()).collect::<Vec<_>>(), ["app-editors/vim"]);
    assert!(l.find("app-editors/nano").is_none());
    // a damaged file is not an index
    std::fs::write(&path, b"PORTIDX1\x05").unwrap();
    assert!(Loaded::open(&path).is_none());
}

#[test]
fn freshness_follows_repositories_and_config() {
    let (_d, inp) = system();
    let (h, _) = index::build(&inp, "amd64", "amd64");
    assert_eq!(index::freshness(&h, &inp), Freshness::Fresh);
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(inp.portage_dir.join("package.mask"), "app-editors/vim\n").unwrap();
    assert_eq!(index::freshness(&h, &inp), Freshness::ConfigChanged, "a new mask file: visibility only");
    std::fs::write(inp.repos[0].1.join("metadata/md5-cache/app-editors/nano-8.0"), "KEYWORDS=amd64\n").unwrap();
    assert_eq!(index::freshness(&h, &inp), Freshness::Stale, "a new package in the cache");
    let (h2, _) = index::build(&inp, "amd64", "amd64");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(inp.repos[1].1.join("gui-wm/hyprland/hyprland-0.52.0.ebuild"), "KEYWORDS=\"~amd64\"\n").unwrap();
    assert_eq!(index::freshness(&h2, &inp), Freshness::Stale, "a new ebuild in an overlay without a cache");
}

#[test]
fn refresh_writes_and_reuses() {
    use port_cli::config::Config;
    use port_cli::runner::executor::Executor;
    let (d, inp) = system();
    let r = d.path();
    // the config-driven path: repos.conf, a fake portageq for ACCEPT_KEYWORDS/ARCH
    w(r, "etc/portage/repos.conf", &format!("[gentoo]\nlocation = {}\n\n[hyproverlay]\nlocation = {}\n", inp.repos[0].1.display(), inp.repos[1].1.display()));
    let bin = r.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_script(&bin, "portageq", &format!("echo x >> '{}/portageq.calls'\necho 'ACCEPT_KEYWORDS=\"amd64\"'\necho 'ARCH=\"amd64\"'", r.display()));
    let mut cfg = Config::default();
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.edb_dep = inp.edb_dep.clone();
    cfg.paths.index = Some(r.join("cache/index.bin"));
    let exec = Executor::with_path(&bin);
    assert_eq!(index::refresh(&cfg, &exec, cfg.paths.index.as_ref().unwrap()).unwrap(), (5, 10));
    assert!(index::open_fresh(&cfg, &exec, 1000).is_some(), "fresh: a user reads it");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(r.join("etc/portage/package.mask"), "app-editors/vim\n").unwrap();
    let l = index::open_fresh(&cfg, &exec, 1000).unwrap();
    assert_eq!(l.candidate(l.find("app-editors/vim").unwrap()).unwrap().best_version().map(|v| v.masked), Some(true), "visibility recomputed in memory");
    std::fs::write(inp.repos[0].1.join("metadata/md5-cache/app-editors/nano-8.0"), "KEYWORDS=amd64\n").unwrap();
    assert!(index::open_fresh(&cfg, &exec, 1000).is_none(), "stale and not writable: the caller falls back to eix");
    assert!(index::open_fresh(&cfg, &exec, 0).unwrap().find("app-editors/nano").is_some(), "root rebuilds it");
    let calls = std::fs::read_to_string(r.join("portageq.calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "ACCEPT_KEYWORDS is asked for once, then reused while make.conf and the profile stay");
}

fn installed(cpv_slot: &[(&str, &str, &str, &str)]) -> Vec<port_cli::backend::vdb::InstalledPkg> {
    cpv_slot.iter().map(|(c, n, v, s)| port_cli::backend::vdb::InstalledPkg { category: c.to_string(), name: n.to_string(), version: v.to_string(), slot: s.to_string(), repo: "gentoo".into() }).collect()
}

#[test]
fn fast_update_targets_follow_slots_and_world() {
    let (d, inp) = system();
    let (h, pkgs) = index::build(&inp, "amd64", "amd64");
    let path = d.path().join("index.bin");
    index::save(&path, &h, &pkgs).unwrap();
    let l = Loaded::open(&path).unwrap();
    let inst = installed(&[
        ("app-editors", "vim", "9.0.0", "0"),
        ("app-editors", "vim-core", "9.1.0", "0"),
        ("dev-lang", "python", "3.12.4", "3.12"),
        ("gui-wm", "hyprland", "0.50.0", "0"),
        ("app-misc", "gone", "1.0", "0"),
    ]);
    let world: Vec<String> = ["app-editors/vim:0", "dev-lang/python", "virtual/editor", "@custom", ">=gui-wm/hyprland-0.50"].iter().map(|s| s.to_string()).collect();
    let t = index::update_targets(&l, &inst, &world, None);
    let got: Vec<(&str, &str, &str)> = t.iter().map(|t| (t.atom.as_str(), t.installed.as_str(), t.available.as_str())).collect();
    assert_eq!(
        got,
        [
            ("app-editors/vim:0", "9.0.0", "9.1.0"), // ~amd64 9.2.0 is not visible
            ("gui-wm/hyprland:0", "0.50.0", "0.51.0"), // keyworded in package.accept_keywords
            ("dev-lang/python", "3.12.4", "3.13.0"), // @world entry: newest slot (3.14 is masked)
            ("virtual/editor", "-", "0-r7"),         // in @world, not installed
        ]
    );
    // nothing newer: nothing to do
    let up_to_date = installed(&[("app-editors", "vim", "9.1.0", "0"), ("dev-lang", "python", "3.13.0", "3.13")]);
    assert!(index::update_targets(&l, &up_to_date, &["dev-lang/python".to_string()], None).is_empty());
}

#[test]
fn fast_update_runs_one_targeted_emerge() {
    use port_cli::cli::UpdateArgs;
    use port_cli::commands::{cmd_update, Ctx};
    use port_cli::config::Config;
    use port_cli::runner::executor::Executor;
    let (d, inp) = system();
    let r = d.path();
    w(r, "etc/portage/repos.conf", &format!("[gentoo]\nlocation = {}\n\n[hyproverlay]\nlocation = {}\n", inp.repos[0].1.display(), inp.repos[1].1.display()));
    w(r, "vdb/app-editors/vim-9.0.0/SLOT", "0\n");
    w(r, "vdb/dev-lang/python-3.13.0/SLOT", "3.13\n");
    w(r, "world", "app-editors/vim\ndev-lang/python\n");
    let bin = r.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_script(&bin, "portageq", "echo 'ACCEPT_KEYWORDS=\"amd64\"'\necho 'ARCH=\"amd64\"'");
    write_script(&bin, "emerge", &format!("echo \"$@\" >> '{}/emerge.args'", r.display()));
    let mut cfg = Config::default();
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.edb_dep = inp.edb_dep.clone();
    cfg.paths.index = Some(r.join("cache/index.bin"));
    cfg.paths.vdb = r.join("vdb");
    cfg.paths.world_file = r.join("world");
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.output.save_session_logs = false;
    let ctx = Ctx { cfg, exec: Executor::with_path(&bin), euid: 0, no_tui: true };
    assert_eq!(cmd_update(&ctx, &UpdateArgs { pretend: true, fast: true, ..Default::default() }).unwrap(), 0);
    let args = std::fs::read_to_string(r.join("emerge.args")).unwrap();
    assert_eq!(args.lines().count(), 1, "one emerge, no @world walk: {args}");
    assert!(args.starts_with("--pretend --verbose --update --oneshot"), "{args}");
    assert!(args.contains("--dynamic-deps=n") && !args.contains("--jobs"), "{args}");
    assert!(args.trim_end().ends_with("app-editors/vim:0"), "only the package with a newer version: {args}");
    assert!(!args.contains("@world"));
}

#[test]
fn port_updates_from_the_index_never_offers_older_versions() {
    let (d, inp) = system();
    let (h, pkgs) = index::build(&inp, "amd64", "amd64");
    let path = d.path().join("index.bin");
    index::save(&path, &h, &pkgs).unwrap();
    let l = Loaded::open(&path).unwrap();
    let list = |inst: &[(&str, &str, &str, &str)]| port_cli::commands::index_updates(&l, &installed(inst)).into_iter().map(|u| (u.package, u.installed.join(","), u.available)).collect::<Vec<_>>();
    // newest installed (also a ~arch one newer than anything installable): nothing to offer
    assert!(list(&[("app-editors", "vim", "9.1.0", "0"), ("app-editors", "vim-core", "9.1.0", "0"), ("gui-wm", "hyprland", "0.51.0", "0")]).is_empty());
    assert!(list(&[("app-editors", "vim", "9.2.0", "0")]).is_empty());
    assert_eq!(list(&[("app-editors", "vim", "9.0.0", "0")]), [("app-editors/vim".to_string(), "9.0.0".to_string(), "9.1.0".to_string())]);
    // two slots installed, each newest in its slot: nothing; the slot is named when it matters
    assert!(list(&[("dev-lang", "python", "3.12.4", "3.12"), ("dev-lang", "python", "3.13.0", "3.13")]).is_empty());
    w(d.path(), "gentoo/metadata/md5-cache/dev-lang/python-3.12.5", "KEYWORDS=amd64\nSLOT=3.12\n");
    let (h, pkgs) = index::build(&inp, "amd64", "amd64");
    index::save(&path, &h, &pkgs).unwrap();
    let l = Loaded::open(&path).unwrap();
    let got: Vec<_> = port_cli::commands::index_updates(&l, &installed(&[("dev-lang", "python", "3.12.4", "3.12"), ("dev-lang", "python", "3.13.0", "3.13")])).into_iter().map(|u| u.package).collect();
    assert_eq!(got, ["dev-lang/python:3.12"]);
}

#[test]
fn ebuild_text_is_read_for_the_common_shapes() {
    use index::parse_ebuild;
    let text = "EAPI=8\n\nif [[ ${PV} == 9999 ]]; then\n\tinherit git-r3\n\tEGIT_REPO_URI=\"https://x\"\nelse\n\tSRC_URI=\"https://y\"\n\tKEYWORDS=\"~amd64 ~arm64\"\nfi\nSLOT=\"0/$(ver_cut 1-2)\"\nIUSE='X +systemd' # trailing comment\nIUSE+=\" wayland\"\nDESCRIPTION=\"A\n\tmulti-line\n\tvalue\"\n";
    let m = parse_ebuild(text, "0.51.2");
    assert_eq!((m.keywords.as_str(), m.slot.as_str(), m.iuse.as_str(), m.desc.as_str()), ("~amd64 ~arm64", "0/0.51", "X +systemd wayland", "A multi-line value"));
    assert_eq!(parse_ebuild(text, "9999").keywords, "", "the live branch has no keywords");
    let one = "[[ ${PV} != *9999* ]] && KEYWORDS=\"~amd64\"\nSLOT=\"${PV%%.*}\"\n";
    assert_eq!(parse_ebuild(one, "2.4.1").keywords, "~amd64");
    assert_eq!(parse_ebuild(one, "2.4.1").slot, "2");
    assert_eq!(parse_ebuild(one, "9999").keywords, "");
    let m = parse_ebuild("KEYWORDS=\"${MY_KEYWORDS}\"\n", "1.0");
    assert_eq!((m.keywords.as_str(), m.slot.as_str()), ("", "0"), "other variables are not guessed; SLOT defaults to 0");
    assert_eq!(index::ver_cut("1-2", "1.2.3_rc1"), Some("1.2".into()));
    assert_eq!(index::ver_cut("3-", "1.2.3b"), Some("3b".into()));
    assert_eq!(index::ver_cut("1", "2024.05"), Some("2024".into()));
}

#[test]
fn portage_cache_entries_are_used_only_while_they_match_the_ebuild() {
    let d = tempfile::tempdir().unwrap();
    let ebuild = d.path().join("x-1.ebuild");
    let entry = d.path().join("x-1");
    std::fs::write(&ebuild, "KEYWORDS=\"~amd64\"\n").unwrap();
    std::fs::write(&entry, "KEYWORDS=amd64\n").unwrap();
    let secs = std::fs::metadata(&ebuild).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(index::edb_fresh(&format!("KEYWORDS=amd64\n_mtime_={secs}\n"), &entry, &ebuild));
    assert!(!index::edb_fresh(&format!("KEYWORDS=amd64\n_mtime_={}\n", secs - 100), &entry, &ebuild), "the ebuild changed since");
    assert!(index::edb_fresh("KEYWORDS=amd64\n", &entry, &ebuild), "no _mtime_: written after the ebuild");
}

/// An overlay without any cache, the way hyproverlay or steam-overlay are synced.
fn overlay_system() -> (tempfile::TempDir, Inputs, Loaded) {
    let (d, mut inp) = system();
    let r = d.path().to_path_buf();
    // keywords from an eclass: port cannot tell, Portage can
    w(&r, "steam/games-util/steam-launcher/steam-launcher-1.0.0.79.ebuild", "EAPI=8\nKEYWORDS=\"~amd64\"\n");
    w(&r, "steam/games-util/steam-launcher/steam-launcher-1.0.0.81.ebuild", "EAPI=8\ninherit steam\nKEYWORDS=\"${STEAM_KEYWORDS}\"\n");
    w(&r, "steam/profiles/repo_name", "steam-overlay\n");
    // the installed slot is gone from the tree; the package moved to another slot
    md5(&r, "dev-libs/libfoo-2.0", "amd64", "2", "libfoo");
    // the installed version is masked, an older one in the slot is not
    md5(&r, "net-misc/bar-1.0", "amd64", "0", "bar");
    md5(&r, "net-misc/bar-1.1", "amd64", "0", "bar");
    w(&r, "etc/portage/package.mask", "=net-misc/bar-1.1\n");
    w(&r, "etc/portage/package.accept_keywords", "gui-wm/hyprland\ngames-util/steam-launcher\n");
    inp.repos.push(("steam-overlay".into(), r.join("steam")));
    let (h, pkgs) = index::build(&inp, "amd64", "amd64");
    let path = r.join("index.bin");
    index::save(&path, &h, &pkgs).unwrap();
    let l = Loaded::open(&path).unwrap();
    (d, inp, l)
}

#[test]
fn fast_update_hands_overlay_versions_slot_moves_masks_and_use_changes_to_portage() {
    use index::Why;
    let (_d, _inp, l) = overlay_system();
    assert_eq!(l.header.sources, [[8 + 3, 0, 0], [0, 1, 1], [0, 0, 2]], "per repository: metadata cache, Portage's cache, ebuild text");
    let mut inst = installed(&[
        ("games-util", "steam-launcher", "1.0.0.79", "0"),
        ("dev-libs", "libfoo", "1.5", "1"),
        ("net-misc", "bar", "1.1", "0"),
        ("app-editors", "vim-core", "9.1.0", "0"),
        ("app-editors", "vim", "9.1.0", "0"),
    ]);
    inst[0].repo = "steam-overlay".into();
    let mut iuse = std::collections::HashMap::new();
    iuse.insert("app-editors/vim-core-9.1.0".to_string(), "+a".to_string());
    iuse.insert("app-editors/vim-9.1.0".to_string(), "a +b".to_string());
    let t = index::update_targets(&l, &inst, &[], Some(&iuse));
    let got: Vec<(&str, &str, &str, &str, Why, &str)> = t.iter().map(|t| (t.atom.as_str(), t.installed.as_str(), t.available.as_str(), t.repo.as_str(), t.why, t.detail.as_str())).collect();
    assert_eq!(
        got,
        [
            ("app-editors/vim-core:0", "9.1.0", "9.1.0", "gentoo", Why::UseFlags, "IUSE +b"),
            ("dev-libs/libfoo", "1.5", "2.0", "gentoo", Why::SlotMoved, ""),
            ("games-util/steam-launcher:0", "1.0.0.79", "1.0.0.81", "steam-overlay", Why::Unverified, ""),
            ("net-misc/bar:0", "1.1", "1.1", "gentoo", Why::Masked, ""),
        ]
    );
    // `port updates` lists versions only
    let ups: Vec<String> = port_cli::commands::index_updates(&l, &inst).into_iter().map(|u| u.package).collect();
    assert_eq!(ups, ["dev-libs/libfoo", "games-util/steam-launcher"]);
}

#[test]
fn fast_update_output_names_reasons_and_repositories() {
    use port_cli::backend::usecheck::{parse, Rebuild, Report};
    let (_d, _inp, l) = overlay_system();
    let mut inst = installed(&[("games-util", "steam-launcher", "1.0.0.79", "0"), ("app-editors", "vim", "9.1.0", "0"), ("dev-lang", "python", "3.12.4", "3.12")]);
    inst[0].repo = "steam-overlay".into();
    inst.push(port_cli::backend::vdb::InstalledPkg { category: "x11-misc".into(), name: "old".into(), version: "1".into(), slot: "0".into(), repo: "removed-overlay".into() });
    let mut t = index::update_targets(&l, &inst, &[], None);
    let rep = parse("app-editors/vim-9.1.0\t+b -a iuse+c\ndev-lang/python-3.12.4\t-sqlite\nFAILED\tx11-misc/old-1: KeyError\nEND 5 3 1\n").unwrap();
    assert_eq!((rep.installed, rep.compared, rep.failed, rep.errors.clone()), (5, 3, 1, vec!["x11-misc/old-1: KeyError".to_string()]));
    let rebuilds = rep.rebuilds;
    assert_eq!(rebuilds[0], Rebuild { cpf: "app-editors/vim-9.1.0".into(), use_changed: vec!["+b".into(), "-a".into()], iuse_changed: vec!["+c".into()] });
    assert_eq!(parse("END 0 0 0\n"), Some(Report::default()));
    assert!(parse("app-editors/vim-9.1.0\t+b\n").is_none(), "cut short: no answer");
    port_cli::commands::add_rebuilds(&mut t, &inst, &rebuilds);
    let lines = port_cli::commands::target_lines(&t).join("\n");
    assert!(lines.contains("newer version, keywords checked by Portage (1):"), "{lines}");
    assert!(lines.contains("games-util/steam-launcher:0  steam-overlay  1.0.0.79 -> 1.0.0.81"), "{lines}");
    assert!(lines.contains("USE flags changed (2):"), "{lines}");
    assert!(lines.contains("app-editors/vim:0") && lines.contains("9.1.0  (USE +b -a; IUSE +c)"), "{lines}");
    assert!(lines.contains("dev-lang/python:3.12") && lines.contains("(USE -sqlite)"), "{lines}");
    let repos = port_cli::commands::repo_lines(&l.header, &inst).join("\n");
    assert!(repos.contains("gentoo         11 versions from its metadata cache; 2 installed"), "{repos}");
    assert!(repos.contains("hyproverlay    2 versions: 1 from Portage's cache, 1 read from the ebuild (Portage checks keywords and slot)"), "{repos}");
    assert!(repos.contains("steam-overlay  2 versions: 2 read from the ebuild (Portage checks keywords and slot); 1 installed"), "{repos}");
    assert!(repos.contains("removed-overlay  not configured now: 1 installed package(s) left as they are"), "{repos}");
}

#[test]
fn fast_update_adds_the_use_rebuilds_portage_reports() {
    use port_cli::cli::UpdateArgs;
    use port_cli::commands::{cmd_update, Ctx};
    use port_cli::config::Config;
    use port_cli::runner::executor::Executor;
    let (d, inp) = system();
    let r = d.path();
    w(r, "etc/portage/repos.conf", &format!("[gentoo]\nlocation = {}\n\n[hyproverlay]\nlocation = {}\n", inp.repos[0].1.display(), inp.repos[1].1.display()));
    w(r, "vdb/app-editors/vim-9.0.0/SLOT", "0\n");
    w(r, "vdb/dev-lang/python-3.13.0/SLOT", "3.13\n");
    w(r, "vdb/dev-lang/python-3.13.0/USE", "amd64 sqlite\n");
    w(r, "world", "app-editors/vim\ndev-lang/python\n");
    let bin = r.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    write_script(&bin, "portageq", "echo 'ACCEPT_KEYWORDS=\"amd64\"'\necho 'ARCH=\"amd64\"'");
    write_script(&bin, "emerge", &format!("echo \"$@\" >> '{}/emerge.args'", r.display()));
    // Portage's answer: python was built with sqlite, which is off now
    write_script(&bin, "python3", &format!("echo \"$3 $4\" > '{}/python.args'\nprintf 'dev-lang/python-3.13.0\\t-sqlite\\nEND 2 2 0\\n'", r.display()));
    let mut cfg = Config::default();
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.edb_dep = inp.edb_dep.clone();
    cfg.paths.index = Some(r.join("cache/index.bin"));
    cfg.paths.vdb = r.join("vdb");
    cfg.paths.world_file = r.join("world");
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.output.save_session_logs = false;
    let ctx = Ctx { cfg, exec: Executor::with_path(&bin), euid: 0, no_tui: true };
    assert_eq!(cmd_update(&ctx, &UpdateArgs { pretend: true, fast: true, ..Default::default() }).unwrap(), 0);
    let args = std::fs::read_to_string(r.join("emerge.args")).unwrap();
    assert!(args.contains("--newuse") && args.trim_end().ends_with("app-editors/vim:0 dev-lang/python:3.13"), "{args}");
    let py = std::fs::read_to_string(r.join("python.args")).unwrap();
    assert!(py.starts_with("newuse "), "{py}");
    // Portage failing for most packages is no answer: port falls back instead of reporting nothing
    std::fs::remove_file(r.join("emerge.args")).unwrap();
    write_script(&bin, "python3", "printf 'FAILED\\tdev-lang/python-3.13.0: boom\\nEND 2 0 2\\n'");
    w(r, "vdb/dev-lang/python-3.13.0/IUSE", "a +b\n");
    assert_eq!(cmd_update(&ctx, &UpdateArgs { pretend: true, fast: true, ..Default::default() }).unwrap(), 0);
    let args = std::fs::read_to_string(r.join("emerge.args")).unwrap();
    assert!(args.trim_end().ends_with("app-editors/vim:0"), "{args}");
    std::fs::remove_file(r.join("vdb/dev-lang/python-3.13.0/IUSE")).unwrap();
    // Portage unavailable: port compares IUSE itself (built with none, the ebuild has `+a b` now)
    std::fs::remove_file(r.join("emerge.args")).unwrap();
    write_script(&bin, "python3", "echo 'ModuleNotFoundError: No module named portage' >&2; exit 1");
    assert_eq!(cmd_update(&ctx, &UpdateArgs { pretend: true, fast: true, ..Default::default() }).unwrap(), 0);
    let args = std::fs::read_to_string(r.join("emerge.args")).unwrap();
    assert!(args.trim_end().ends_with("app-editors/vim:0 dev-lang/python:3.13"), "{args}");
    // same IUSE recorded: nothing to rebuild
    w(r, "vdb/dev-lang/python-3.13.0/IUSE", "a +b\n");
    std::fs::remove_file(r.join("emerge.args")).unwrap();
    assert_eq!(cmd_update(&ctx, &UpdateArgs { pretend: true, fast: true, ..Default::default() }).unwrap(), 0);
    let args = std::fs::read_to_string(r.join("emerge.args")).unwrap();
    assert!(args.trim_end().ends_with("app-editors/vim:0"), "{args}");
}
