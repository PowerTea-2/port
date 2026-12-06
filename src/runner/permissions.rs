use crate::errors::PortError;

pub fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Fails with guidance to use `sudo port ...`. Never spawns sudo itself.
pub fn require_root(euid: u32, op: &str, invocation: &str) -> Result<(), PortError> {
    if euid == 0 {
        Ok(())
    } else {
        Err(PortError::RootRequired {
            op: op.to_string(),
            invocation: invocation.to_string(),
        })
    }
}

/// The primary group of `uid` from the passwd database.
pub fn primary_gid(uid: u32) -> Option<u32> {
    // SAFETY: getpwuid returns a pointer to static storage or null; read immediately.
    let pw = unsafe { libc::getpwuid(uid) };
    if pw.is_null() {
        return None;
    }
    // SAFETY: pw is non-null.
    Some(unsafe { (*pw).pw_gid })
}

/// Opens `path` for appending (created if missing) without following a symlink in its last
/// component: a state or log file swapped for a symlink is refused instead of redirecting root's write.
pub fn open_append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().create(true).append(true).custom_flags(libc::O_NOFOLLOW).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_refuses_a_symlinked_state_file() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let (victim, log) = (d.path().join("victim"), d.path().join("actions.jsonl"));
        std::fs::write(&victim, "original\n").unwrap();
        std::os::unix::fs::symlink(&victim, &log).unwrap();
        assert!(open_append(&log).is_err(), "symlink is not followed");
        let a = crate::workflow::actions::Action { ts: 1, command: "fetch".into(), detail: "@world".into(), exit: 0, dry_run: true };
        assert!(crate::workflow::actions::append(&log, &a).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original\n");
        let plain = d.path().join("plain.jsonl");
        open_append(&plain).unwrap().write_all(b"x\n").unwrap();
        open_append(&plain).unwrap().write_all(b"y\n").unwrap();
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), "x\ny\n");
    }

    #[test]
    fn root_ok_user_denied() {
        assert!(require_root(0, "update", "update").is_ok());
        let e = require_root(1000, "update", "update --pretend").unwrap_err();
        let m = e.to_string();
        assert!(m.contains("sudo port update --pretend"));
        assert!(m.contains("root"));
    }
}
