//! Section 2: nothing user-controlled chooses what root executes or where root writes.
use port_cli::runner::executor::{Executor, TRUSTED_BIN_DIRS};
use std::path::Path;

fn src_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            src_files(&p, out);
        } else if p.extension().map_or(false, |x| x == "rs") {
            out.push(p);
        }
    }
}

fn all_source() -> Vec<(std::path::PathBuf, String)> {
    let mut f = Vec::new();
    src_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut f);
    f.into_iter().map(|p| { let t = std::fs::read_to_string(&p).unwrap(); (p, t) }).collect()
}

#[test]
fn bin_override_env_vars_have_no_effect_as_root() {
    for var in ["PORT_EMERGE_BIN", "PORT_PORTAGEQ_BIN", "PORT_EIX_BIN", "PORT_EQUERY_BIN"] {
        std::env::set_var(var, "/tmp/evil");
    }
    let d = tempfile::tempdir().unwrap();
    let evil = d.path().join("emerge");
    std::fs::write(&evil, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&evil, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::env::set_var("PATH", d.path());
    let got = Executor::new().which("emerge");
    if unsafe { libc::geteuid() } == 0 {
        // root ignores PATH and env: only fixed system directories are searched
        if let Some(p) = got {
            assert!(TRUSTED_BIN_DIRS.iter().any(|t| p.starts_with(t)), "{p:?}");
        }
        assert!(Executor::new().which("/tmp/evil").is_none());
        assert!(Executor::new().which(&evil.display().to_string()).is_none());
    }
    // no source file reads a *_BIN override variable
    for (p, t) in all_source() {
        assert!(!t.contains("_BIN\""), "{}: reads a binary override variable", p.display());
    }
}

#[test]
fn no_nested_sudo_or_setuid_anywhere() {
    for (p, t) in all_source() {
        if p.ends_with("tests") {
            continue;
        }
        // The one place that may name sudo/doas is the dashboard elevation module; it refuses to run
        // as root (see its `plan` guard and tests). Nothing else may.
        let elevation_module = p.ends_with("elevate.rs") || p.ends_with("config.rs") || p.ends_with("commands/menu.rs");
        let banned_here: &[&str] = if elevation_module {
            &["setuid(", "seteuid(", "setgid(", "setresuid(", "chmod u+s", "S_ISUID"]
        } else {
            &["Command::new(\"sudo\")", "Command::new(\"doas\")", "\"sudo\".to_string()", "setuid(", "seteuid(", "setgid(", "setresuid(", "chmod u+s", "S_ISUID"]
        };
        for banned in banned_here {
            assert!(!t.contains(banned), "{}: contains {banned}", p.display());
        }
    }
}

#[test]
fn no_custom_portage_lock_gate() {
    for (p, t) in all_source() {
        let l = t.to_lowercase();
        for banned in ["portage.lock", "vdb_lock", ".portage_lock", "/var/lib/portage/lock", "mtx.lock", "flock(libc::lock_ex"] {
            assert!(!l.contains(banned), "{}: custom lock gate ({banned})", p.display());
        }
    }
}
