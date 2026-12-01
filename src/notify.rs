//! Desktop notification after long runs (`[interface] notify = true`). Under sudo the message is
//! delivered to the invoking user's session by running `notify-send` as that uid (child process
//! only: `port` itself never changes identity, and nothing here starts sudo). Root is never a target.
use crate::runner::executor::Executor;
use std::os::unix::process::CommandExt;

/// Runs longer than this notify.
pub const MIN_SECS: u64 = 600;

pub fn should_notify(enabled: bool, elapsed_secs: u64) -> bool {
    enabled && elapsed_secs >= MIN_SECS
}

/// `$SUDO_UID` as a plain number, never 0.
pub fn invoking_uid(sudo_uid: Option<&str>) -> Option<u32> {
    sudo_uid?.trim().parse::<u32>().ok().filter(|u| *u != 0)
}

pub fn message(workflow: &str, ok: bool, secs: u64) -> (String, String) {
    let clean = |s: &str| crate::ui::larry::sanitize(s).unwrap_or_default();
    (clean("port"), clean(&format!("{workflow} {} after {}m", if ok { "finished" } else { "failed" }, secs / 60)))
}

/// `uid`: the user to notify (None = the current, unprivileged user). Best effort: returns false
/// when `notify-send` is missing or fails; never an error for the caller.
pub fn send(exec: &Executor, uid: Option<u32>, summary: &str, body: &str) -> bool {
    if exec.which("notify-send").is_none() {
        return false;
    }
    let Ok(mut cmd) = exec.command_for("notify-send", &["--app-name=port".to_string(), summary.to_string(), body.to_string()]) else { return false };
    if let Some(u) = uid {
        // SAFETY: geteuid has no preconditions.
        if u != unsafe { libc::geteuid() } {
            cmd.uid(u).gid(u32::MAX.min(u)); // gid falls back to the uid; the user's primary group is not looked up
        }
        cmd.env("XDG_RUNTIME_DIR", format!("/run/user/{u}"));
        cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{u}/bus"));
    }
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_and_uid_rules() {
        assert!(should_notify(true, 600) && !should_notify(true, 599) && !should_notify(false, 9999));
        assert_eq!(invoking_uid(Some("1000")), Some(1000));
        assert_eq!(invoking_uid(Some("0")), None);
        assert_eq!(invoking_uid(Some("1000; rm -rf /")), None);
        assert_eq!(invoking_uid(None), None);
    }

    #[test]
    fn message_is_sanitized() {
        let (s, b) = message("Update \x1b[31m@world\x07", true, 725);
        assert_eq!(s, "port");
        assert_eq!(b, "Update @world finished after 12m");
    }
}
