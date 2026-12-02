//! P0 review item 3: under sudo, `patch add` reads the file with the invoking user's rights.
//! Runs only as root (it switches to uid 65534 to read); sets SUDO_UID, so it lives in its own binary.
use port_cli::commands::Ctx;
use port_cli::config::Config;
use port_cli::runner::executor::Executor;
use std::os::unix::fs::PermissionsExt;

#[test]
fn root_only_files_are_refused_readable_ones_accepted() {
    if unsafe { libc::geteuid() } != 0 {
        return; // nothing to switch from
    }
    let d = tempfile::tempdir().unwrap();
    std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let secret = d.path().join("secret.diff");
    let open = d.path().join("open.diff");
    for f in [&secret, &open] {
        std::fs::write(f, "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n").unwrap();
    }
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::env::set_var("SUDO_UID", "65534");
    let ctx = Ctx { cfg: Config::default(), exec: Executor::new(), euid: 0, no_tui: true };
    let e = port_cli::patches::read_as_invoking_user(&ctx, &secret).unwrap_err().to_string();
    assert!(e.contains("you cannot read this file"), "{e}");
    assert!(port_cli::patches::read_as_invoking_user(&ctx, &open).unwrap().contains("+++ b/x"));
    std::env::remove_var("SUDO_UID");
}
