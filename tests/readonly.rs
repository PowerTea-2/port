mod common;
use common::*;
use port_cli::commands::{cmd_news, cmd_why, cmd_world, parse_unread_news, Ctx};
use port_cli::config::Config;
use port_cli::runner::executor::Executor;

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    std::fs::create_dir_all(r.join("bin")).unwrap();
    let pkg = |cat: &str, pf: &str, slot: &str| {
        let p = r.join("vdb").join(cat).join(pf);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("SLOT"), format!("{slot}\n")).unwrap();
        std::fs::write(p.join("repository"), "gentoo\n").unwrap();
        std::fs::write(p.join("BUILD_TIME"), "1700000000\n").unwrap();
    };
    pkg("app-editors", "vim-9.1.0", "0");
    pkg("x11-libs", "libdrm-2.4.120", "0");
    std::fs::write(r.join("world"), "# c\napp-editors/vim\n@selected\nsys-apps/gone\n").unwrap();
    let mut cfg = Config::default();
    cfg.paths.vdb = r.join("vdb");
    cfg.paths.world_file = r.join("world");
    let ctx = Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 1000, no_tui: true };
    (d, ctx)
}

#[test]
fn world_and_why_are_read_only_and_work_without_root() {
    let (d, ctx) = env();
    let before = std::fs::read_to_string(d.path().join("world")).unwrap();
    assert_eq!(cmd_world(&ctx).unwrap(), 0);
    // reverse dependencies come from the vdb; no external tool is run
    std::fs::write(d.path().join("vdb/app-editors/vim-9.1.0/RDEPEND"), "x11-libs/libdrm:0= sys-libs/ncurses\n").unwrap();
    write_script(&d.path().join("bin"), "equery", "touch \"$0.ran\"");
    assert_eq!(cmd_why(&ctx, "app-editors/vim").unwrap(), 0);
    assert_eq!(cmd_why(&ctx, "x11-libs/libdrm").unwrap(), 0);
    assert!(!d.path().join("bin/equery.ran").exists(), "equery is not needed any more");
    assert_eq!(std::fs::read_to_string(d.path().join("world")).unwrap(), before);
}

#[test]
fn why_not_installed_is_a_precondition_error() {
    use port_cli::errors::PortError;
    let (_d, ctx) = env();
    let e = cmd_why(&ctx, "nope/none").unwrap_err();
    assert!(matches!(e.downcast_ref::<PortError>(), Some(PortError::Precondition(_))));
}

#[test]
fn news_lists_only_unread_and_points_to_eselect() {
    let out = "Gentoo news items:\n  [1]   N  2024-03-01  Python 3.12 default\n  [2]      2023-01-01  Old news\n  [3]   N  2024-05-09  Plasma 6 update\n";
    let u = parse_unread_news(out);
    assert_eq!(u, vec![("2024-03-01".into(), "Python 3.12 default".into()), ("2024-05-09".into(), "Plasma 6 update".into())]);
    let (d, ctx) = env();
    write_script(&d.path().join("bin"), "eselect", &format!("/bin/cat <<'EOF'\n{out}EOF"));
    assert_eq!(cmd_news(&ctx).unwrap(), 0);
}

#[test]
fn news_without_eselect_is_a_missing_tool_error() {
    use port_cli::errors::PortError;
    let (_d, ctx) = env();
    let e = cmd_news(&ctx).unwrap_err();
    assert!(matches!(e.downcast_ref::<PortError>(), Some(PortError::ToolMissing { .. })));
}

#[test]
fn bare_names_resolve_to_the_installed_category_and_ambiguity_is_reported() {
    use port_cli::commands::resolve_installed_query;
    let (d, ctx) = env();
    let installed = port_cli::backend::vdb::scan(&ctx.cfg.paths.vdb);
    assert_eq!(resolve_installed_query(&installed, "vim").unwrap().cat_pn, "app-editors/vim");
    assert_eq!(resolve_installed_query(&installed, "app-editors/vim").unwrap().cat_pn, "app-editors/vim");
    assert!(resolve_installed_query(&installed, "nothing").unwrap_err().to_string().contains("not installed"));
    let p = d.path().join("vdb/x11-libs/vim-1.0");
    std::fs::create_dir_all(&p).unwrap();
    std::fs::write(p.join("SLOT"), "0\n").unwrap();
    let installed = port_cli::backend::vdb::scan(&ctx.cfg.paths.vdb);
    let e = resolve_installed_query(&installed, "vim").unwrap_err().to_string();
    assert!(e.contains("app-editors/vim") && e.contains("x11-libs/vim") && e.contains("full category"), "{e}");
    write_script(&d.path().join("bin"), "equery", "echo nothing");
    assert_eq!(cmd_why(&ctx, "libdrm").unwrap(), 0);
}

#[test]
fn news_uses_count_first_and_survives_a_failing_list() {
    let (d, ctx) = env();
    // 0 unread: `list` would fail, but is never needed
    write_script(&d.path().join("bin"), "eselect", "case \"$2\" in count) echo 0;; *) echo 'boom' >&2; exit 1;; esac");
    assert_eq!(cmd_news(&ctx).unwrap(), 0);
    // unread but `list` fails with no usable output: the error carries eselect's own message
    write_script(&d.path().join("bin"), "eselect", "case \"$2\" in count) echo 2;; *) echo 'cannot read news dir' >&2; exit 1;; esac");
    let e = cmd_news(&ctx).unwrap_err().to_string();
    assert!(e.contains("cannot read news dir"), "{e}");
}

#[test]
fn belongs_reads_contents_from_the_vdb() {
    use port_cli::commands::cmd_belongs;
    let (d, ctx) = env();
    std::fs::write(d.path().join("vdb/app-editors/vim-9.1.0/CONTENTS"), "dir /usr/bin\nobj /usr/bin/vim abc 1\n").unwrap();
    write_script(&d.path().join("bin"), "equery", "touch \"$0.ran\"");
    assert_eq!(cmd_belongs(&ctx, "/usr/bin/vim").unwrap(), 0);
    assert_eq!(cmd_belongs(&ctx, "/usr/bin/nothing-here").unwrap(), 1);
    assert!(!d.path().join("bin/equery.ran").exists());
}

#[test]
fn check_reads_portage_natively_and_reuses_cached_slow_checks() {
    use port_cli::workflow::check;
    let (d, mut ctx) = env();
    let r = d.path();
    std::fs::create_dir_all(r.join("vdb/sys-apps/portage-3.0.83")).unwrap();
    std::fs::create_dir_all(r.join("repos/gentoo/metadata/glsa")).unwrap();
    ctx.cfg.paths.repos_dir = r.join("repos");
    ctx.cfg.paths.state_dir = Some(r.join("state"));
    ctx.cfg.paths.etc_dir = r.join("etc");
    let calls = r.join("calls");
    write_script(&r.join("bin"), "emerge", &format!("echo emerge >> '{}'", calls.display()));
    write_script(&r.join("bin"), "glsa-check", &format!("echo glsa >> '{}'", calls.display()));
    write_script(&r.join("bin"), "eselect", &format!("echo eselect >> '{}'; echo 0", calls.display()));
    let f = check::run(&ctx.cfg, &ctx.exec, 1000, false);
    assert!(f.iter().any(|x| x.name == "Portage" && x.detail.starts_with("Portage 3.0.83")), "{f:?}");
    let first = std::fs::read_to_string(&calls).unwrap();
    assert!(!first.contains("emerge"), "no Python start-up for the version: {first}");
    assert!(first.contains("glsa") && first.contains("eselect"));
    std::fs::remove_file(&calls).unwrap();
    let f2 = check::run(&ctx.cfg, &ctx.exec, 1000, false);
    assert!(!calls.exists(), "unchanged inputs: nothing re-run");
    assert!(f2.iter().any(|x| x.name == "Security advisories" && x.detail.contains("as of")), "{f2:?}");
}

#[test]
fn news_read_runs_eselect_read_new_and_explains_a_failure() {
    use port_cli::commands::cmd_news_read;
    let (d, mut ctx) = env();
    let args = d.path().join("eselect.args");
    write_script(&d.path().join("bin"), "eselect", &format!("echo \"$@\" > '{}'\necho 'Title: Python 3.13 default'", args.display()));
    assert_eq!(cmd_news_read(&ctx).unwrap(), 0);
    assert_eq!(std::fs::read_to_string(&args).unwrap().trim(), "news read new");
    write_script(&d.path().join("bin"), "eselect", "echo 'permission denied' >&2; exit 1");
    ctx.euid = 1000;
    let e = cmd_news_read(&ctx).unwrap_err().to_string();
    assert!(e.contains("sudo port news read") && e.contains("permission denied"), "{e}");
}
