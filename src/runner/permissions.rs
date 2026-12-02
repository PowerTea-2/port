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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_ok_user_denied() {
        assert!(require_root(0, "update", "update").is_ok());
        let e = require_root(1000, "update", "update --pretend").unwrap_err();
        let m = e.to_string();
        assert!(m.contains("sudo port update --pretend"));
        assert!(m.contains("root"));
    }
}
