mod common;
use common::*;
use port_cli::backend::eix::parse_xml;
use port_cli::commands::{cmd_updates, updates_from, Ctx, Update};
use port_cli::config::Config;
use port_cli::runner::executor::Executor;

const XML: &str = r#"<?xml version="1.0"?>
<eixdump version="2">
<category name="app-editors">
<package name="vim"><description>Vim</description>
<version id="9.0.0" repository="gentoo" installed="1"/>
<version id="9.1.0" repository="gentoo"/>
<version id="9.2.0" repository="gentoo"><mask type="keyword"/></version>
</package>
</category>
<category name="dev-lang">
<package name="python"><description>Python</description>
<version id="3.11.9" slot="3.11" repository="gentoo" installed="1"/>
<version id="3.12.4" slot="3.12" repository="gentoo" installed="1"/>
<version id="3.13.0" slot="3.13" repository="gentoo"/>
</package>
</category>
</eixdump>"#;

fn installed(c: &mut [port_cli::backend::eix::Candidate]) {
    for x in c.iter_mut() {
        x.installed = match x.name.as_str() {
            "vim" => vec!["9.0.0".into()],
            _ => vec!["3.11.9".into(), "3.12.4".into()],
        };
    }
}

#[test]
fn newest_installable_version_that_is_not_installed() {
    let mut c = parse_xml(XML);
    installed(&mut c);
    assert_eq!(
        updates_from(&c),
        vec![
            Update { package: "app-editors/vim".into(), installed: vec!["9.0.0".into()], available: "9.1.0".into() },
            Update { package: "dev-lang/python".into(), installed: vec!["3.11.9".into(), "3.12.4".into()], available: "3.13.0".into() },
        ],
        "the ~arch 9.2.0 is not offered"
    );
}

#[test]
fn installed_newest_or_newer_is_no_update() {
    // regression: the newest installed version was skipped and an older one offered as an "update"
    let mut c = parse_xml(XML);
    for x in c.iter_mut() {
        x.installed = match x.name.as_str() {
            "vim" => vec!["9.1.0".into()],        // the newest installable one
            _ => vec!["3.14.0".into()],           // newer than anything installable
        };
    }
    assert_eq!(updates_from(&c), vec![]);
}

#[test]
fn updates_runs_one_read_only_eix_call() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("fixture.xml"), XML).unwrap();
    write_script(&bin, "eix", &format!("echo \"$@\" >> '{b}/eix.args'\n/bin/cat '{b}/fixture.xml'", b = bin.display()));
    std::fs::create_dir_all(d.path().join("vdb/app-editors/vim-9.0.0")).unwrap();
    let mut cfg = Config::default();
    cfg.paths.vdb = d.path().join("vdb");
    cfg.paths.eix_cache = d.path().join("eix.cache");
    cfg.paths.repos_dir = d.path().join("repos");
    let ctx = Ctx { cfg, exec: Executor::with_path(&bin), euid: 1000, no_tui: true };
    assert_eq!(cmd_updates(&ctx).unwrap(), 0);
    assert_eq!(std::fs::read_to_string(bin.join("eix.args")).unwrap().trim(), "--xml -u");
    // no eix: a clear error, not a crash
    let none = Ctx { exec: Executor::with_path(d.path().join("empty")), ..ctx };
    assert!(cmd_updates(&none).unwrap_err().to_string().contains("eix"));
}

#[test]
fn orphans_from_vdb_world_and_profile() {
    use port_cli::commands::cmd_orphans;
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    let pkg = |cpv: &str, rdepend: &str| {
        let p = r.join("vdb").join(cpv);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("RDEPEND"), rdepend).unwrap();
    };
    pkg("app-editors/vim-9.1", ">=sys-libs/ncurses-6 || ( dev-lang/lua dev-lang/luajit )");
    pkg("sys-libs/ncurses-6.5", "");
    pkg("dev-lang/luajit-2.1", "");
    pkg("app-misc/leftover-1", "dev-libs/onlyleft");
    pkg("dev-libs/onlyleft-2", "");
    pkg("sys-apps/which-2.21", "");
    std::fs::create_dir_all(r.join("profiles/base")).unwrap();
    std::fs::write(r.join("profiles/base/packages"), "*sys-apps/which\n").unwrap();
    std::fs::create_dir_all(r.join("etc/portage")).unwrap();
    std::os::unix::fs::symlink(r.join("profiles/base"), r.join("etc/portage/make.profile")).unwrap();
    std::fs::write(r.join("world"), "app-editors/vim\n").unwrap();
    let mut cfg = Config::default();
    cfg.paths.vdb = r.join("vdb");
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.world_file = r.join("world");
    let ctx = Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 1000, no_tui: true };
    assert_eq!(cmd_orphans(&ctx).unwrap(), 0);
    // without a profile @system is unknown: refuse rather than list system packages
    std::fs::remove_file(r.join("etc/portage/make.profile")).unwrap();
    assert!(cmd_orphans(&ctx).unwrap_err().to_string().contains("profile"));
}

#[test]
fn size_reads_the_vdb_only() {
    use port_cli::commands::cmd_size;
    let d = tempfile::tempdir().unwrap();
    for (cpv, size, repo) in [("www-client/firefox-130.0", "250000000", "gentoo"), ("app-misc/x-1", "1000", "guru"), ("app-misc/nosize-1", "", "")] {
        let p = d.path().join("vdb").join(cpv);
        std::fs::create_dir_all(&p).unwrap();
        if !size.is_empty() {
            std::fs::write(p.join("SIZE"), format!("{size}\n")).unwrap();
            std::fs::write(p.join("repository"), format!("{repo}\n")).unwrap();
        }
    }
    let mut cfg = Config::default();
    cfg.paths.vdb = d.path().join("vdb");
    let ctx = Ctx { cfg, exec: Executor::with_path(d.path().join("bin")), euid: 1000, no_tui: true };
    assert_eq!(cmd_size(&ctx, 2).unwrap(), 0);
    let empty = Ctx { cfg: { let mut c = Config::default(); c.paths.vdb = d.path().join("none"); c }, ..ctx };
    assert_eq!(cmd_size(&empty, 5).unwrap(), 0);
}
