//! `--json` of the read-only commands, through the real binary on a fake system. When the suite
//! runs as root the binary runs as `nobody`: root ignores a user config's [paths] by design.
mod common;
use common::*;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;

fn system() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    let pkg = |cpv: &str, rdepend: &str, size: &str| {
        let p = r.join("vdb").join(cpv);
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("RDEPEND"), rdepend).unwrap();
        std::fs::write(p.join("SIZE"), size).unwrap();
        std::fs::write(p.join("repository"), "gentoo\n").unwrap();
    };
    pkg("app-editors/vim-9.0.0", "sys-libs/ncurses", "3000000");
    pkg("sys-libs/ncurses-6.5", "", "2000000");
    pkg("app-misc/leftover-1", "", "1000");
    std::fs::write(r.join("vdb/app-editors/vim-9.0.0/IUSE"), "+python X\n").unwrap();
    std::fs::write(r.join("vdb/app-editors/vim-9.0.0/USE"), "python amd64\n").unwrap();
    std::fs::create_dir_all(r.join("profiles/base")).unwrap();
    std::fs::write(r.join("profiles/base/packages"), "*sys-libs/ncurses\n").unwrap();
    std::fs::create_dir_all(r.join("etc/portage")).unwrap();
    std::os::unix::fs::symlink(r.join("profiles/base"), r.join("etc/portage/make.profile")).unwrap();
    std::fs::write(r.join("etc/portage/make.conf"), "A=1\n").unwrap();
    std::fs::write(r.join("etc/portage/._cfg0000_make.conf"), "A=2\n").unwrap();
    std::fs::write(r.join("world"), "app-editors/vim\n").unwrap();
    std::fs::write(r.join("emerge.log"), "100:  >>> emerge (1 of 1) app-editors/vim-9.0.0 to /\n160:  ::: completed emerge (1 of 1) app-editors/vim-9.0.0 to /\n").unwrap();
    let bin = r.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("fixture.xml"),
        r#"<?xml version="1.0"?><eixdump version="2"><category name="app-editors"><package name="vim"><description>Vim</description><version id="9.0.0" repository="gentoo"/><version id="9.1.0" repository="gentoo"/></package></category></eixdump>"#,
    )
    .unwrap();
    write_script(&bin, "eix", &format!("/bin/cat '{}/fixture.xml'", bin.display()));
    write_script(&bin, "diff", "exec /usr/bin/diff \"$@\"");
    std::fs::write(
        r.join("config.toml"),
        format!(
            "[paths]\nvdb = \"{0}/vdb\"\netc_dir = \"{0}/etc\"\nworld_file = \"{0}/world\"\nemerge_log = \"{0}/emerge.log\"\neix_cache = \"{0}/eix.cache\"\nrepos_dir = \"{0}/repos\"\n",
            r.display()
        ),
    )
    .unwrap();
    // readable by nobody
    std::process::Command::new("/bin/chmod").args(["-R", "a+rX"]).arg(r).status().unwrap();
    std::fs::set_permissions(r, std::fs::Permissions::from_mode(0o755)).unwrap();
    d
}

fn json(root: &Path, args: &[&str]) -> Value {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_port"));
    c.arg("--config").arg(root.join("config.toml")).arg("--json").args(args);
    c.env("PORT_TEST_PATH", root.join("bin")).env("PORT_TEST_STATE_DIR", root.join("state")).env("HOME", root).env_remove("SUDO_USER").env_remove("SUDO_UID");
    if unsafe { libc::geteuid() } == 0 {
        c.uid(65534).gid(65534);
    }
    let out = c.output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}\n{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn read_only_commands_speak_json() {
    let d = system();
    let r = d.path();
    let s = json(r, &["search", "vim"]);
    assert_eq!(s["results"][0]["package"], "app-editors/vim", "{s}");
    assert_eq!(s["results"][0]["installed"][0], "9.0.0");
    let u = json(r, &["updates"]);
    assert_eq!((u["count"].as_u64(), u["updates"][0]["available"].as_str()), (Some(1), Some("9.1.0")), "{u}");
    let o = json(r, &["orphans"]);
    assert_eq!(o["orphans"][0]["package"], "app-misc/leftover-1", "{o}");
    assert_eq!(o["count"], 1);
    let z = json(r, &["size", "--top", "1"]);
    assert_eq!((z["total_bytes"].as_u64(), z["top"][0]["package"].as_str()), (Some(5_001_000), Some("app-editors/vim-9.0.0")), "{z}");
    let w = json(r, &["why", "sys-libs/ncurses"]);
    assert_eq!(w["required_by"][0]["package"], "app-editors/vim-9.0.0", "{w}");
    let h = json(r, &["history"]);
    assert_eq!((h["merges"][0]["package"].as_str(), h["merges"][0]["duration_secs"].as_u64()), (Some("app-editors/vim-9.0.0"), Some(60)), "{h}");
    let i = json(r, &["info", "app-editors/vim", "--uses", "--deps", "--rdeps"]);
    assert_eq!((i["package"].as_str(), i["installed"][0].as_str(), i["available"][1]["version"].as_str()), (Some("app-editors/vim"), Some("9.0.0"), Some("9.1.0")), "{i}");
    assert_eq!((i["instances"][0]["use"]["python"].as_bool(), i["instances"][0]["use"]["X"].as_bool()), (Some(true), Some(false)), "{i}");
    assert_eq!(i["instances"][0]["dependencies"]["RDEPEND"][0], "sys-libs/ncurses", "{i}");
    let t = json(r, &["tune"]);
    assert_eq!(t["result"], "not_enough_data", "{t}");
    let v = json(r, &["verify", "app-editors/vim"]);
    assert_eq!(v["found"], false, "{v}");
    let e = json(r, &["etc"]);
    assert!(e["pending"][0]["update"].as_str().unwrap().ends_with("._cfg0000_make.conf"), "{e}");
}
