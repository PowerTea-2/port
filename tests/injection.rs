//! P0 review items: no package argument may become an emerge option or a path outside
//! /etc/portage, whichever command it goes through. The fake emerge records every call.
mod common;
use common::*;
use port_cli::commands::{cmd_autounmask, cmd_install, Ctx};
use port_cli::config::{BinpkgMode, Config};
use port_cli::resolver::selection::Prompter;
use port_cli::runner::executor::Executor;
use std::collections::VecDeque;

struct Yes(VecDeque<String>);
impl Prompter for Yes {
    fn ask(&mut self, _: &str) -> std::io::Result<Option<String>> {
        Ok(Some(self.0.pop_front().unwrap_or_else(|| "y".into())))
    }
    fn say(&mut self, _: &str) {}
}

fn env() -> (tempfile::TempDir, Ctx) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path().to_path_buf();
    for x in ["bin", "etc/portage", "vdb", "state"] {
        std::fs::create_dir_all(r.join(x)).unwrap();
    }
    write_script(&r.join("bin"), "emerge", &format!("echo \"$@\" >> '{}/calls'", r.display()));
    write_script(&r.join("bin"), "eselect", &format!("echo \"$@\" >> '{}/calls'", r.display()));
    let mut cfg = Config::default();
    cfg.paths.etc_dir = r.join("etc");
    cfg.paths.vdb = r.join("vdb");
    cfg.paths.state_dir = Some(r.join("state"));
    cfg.paths.emerge_log = r.join("emerge.log");
    cfg.output.save_session_logs = false;
    (d, Ctx { cfg, exec: Executor::with_path(r.join("bin")), euid: 0, no_tui: true })
}

const EVIL: [&str; 5] = ["--config-root=/home/u/evil", "--root=/tmp/x", "-p", "../../../../tmp/evil", "a/../../b"];

#[test]
fn options_and_paths_never_reach_emerge_or_the_filesystem() {
    let (d, ctx) = env();
    let calls = || std::fs::read_to_string(d.path().join("calls")).unwrap_or_default();
    for evil in EVIL {
        let v = vec![evil.to_string()];
        assert!(cmd_install(&ctx, &v, false, false, BinpkgMode::Inherit, &mut Yes(VecDeque::new())).is_err(), "install {evil}");
        assert!(port_cli::commands::cmd_remove(&ctx, &port_cli::cli::RemoveArgs { packages: v.clone(), deselect_only: false }, &mut Yes(VecDeque::new())).is_err(), "remove {evil}");
        assert!(port_cli::maint::cmd_fetch(&ctx, &v, false, false, &mut Yes(VecDeque::new())).is_err(), "fetch {evil}");
        assert!(port_cli::maint::cmd_use(&ctx, evil, &["+x".into()], true, &mut Yes(VecDeque::new())).is_err(), "use {evil}");
        let a = port_cli::cli::AutounmaskArgs { action: None, packages: v.clone(), revert: false, list: false, tidy: false };
        assert!(cmd_autounmask(&ctx, &a, &mut Yes(VecDeque::new())).is_err(), "autounmask {evil}");
        let fix = d.path().join("fix.diff");
        std::fs::write(&fix, "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n").unwrap();
        assert!(port_cli::patches::cmd_patch_add(&ctx, evil, &fix, false, &mut Yes(VecDeque::new())).is_err(), "patch add {evil}");
        assert!(port_cli::maint::cmd_overlay_enable(&ctx, &v, &mut Yes(VecDeque::new())).is_err(), "overlay enable {evil}");
    }
    assert_eq!(calls(), "", "nothing was run");
    assert!(!d.path().join("etc/portage/patches").exists() && !std::path::Path::new("/tmp/evil").exists());
    // the env-file name of build recovery is checked too
    assert!(port_cli::workflow::autounmask::write_env_file(&d.path().join("etc/portage"), "../../x", "").is_err());
}
