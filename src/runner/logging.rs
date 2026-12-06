use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// (year, month, day, hour, minute, second) in UTC.
pub fn civil_from_epoch(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

pub fn fmt_duration(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Default directory for session logs: $XDG_STATE_HOME/port/sessions or ~/.local/state/port/sessions.
pub fn default_session_dir() -> PathBuf {
    if is_root() {
        return PathBuf::from(SYSTEM_LOG_DIR);
    }
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("port/sessions");
    }
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h).join(".local/state/port/sessions");
    }
    PathBuf::from("/var/log/port")
}

/// Directory for port's own state (rebuild journal).
pub fn default_state_dir() -> PathBuf {
    if is_root() {
        return PathBuf::from(SYSTEM_STATE_DIR);
    }
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(x).join("port");
    }
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h).join(".local/state/port");
    }
    PathBuf::from("/var/log/port")
}

/// Under root (sudo) nothing is ever written into the invoking user's home directory.
fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Root's `port` session logs; kept separate from Portage's emerge.log.
pub const SYSTEM_LOG_DIR: &str = "/var/log/port";

/// System-wide journal directory, so `sudo port rebuild` and a plain `port verify` agree.
pub const SYSTEM_STATE_DIR: &str = "/var/lib/port";

pub fn now_secs_pub() -> u64 {
    now_secs()
}

/// Deletes all but the newest `keep` session logs in `dir`. Only port's own names
/// (`YYYYMMDD-HHMMSS-label.log`) are touched.
pub fn prune_session_logs(dir: &Path, keep: usize) {
    let mut logs: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let b = n.as_bytes();
            n.ends_with(".log") && b.len() > 16 && b[..8].iter().all(u8::is_ascii_digit) && b[8] == b'-' && b[9..15].iter().all(u8::is_ascii_digit) && b[15] == b'-'
        })
        .collect();
    if logs.len() <= keep {
        return;
    }
    logs.sort(); // the name starts with the date, so this is oldest first
    for p in &logs[..logs.len() - keep] {
        let _ = std::fs::remove_file(p);
    }
}

/// Raw session log. Captures every byte the child printed, uncut.
pub struct SessionLog {
    file: File,
    path: PathBuf,
    timestamps: bool,
}

impl SessionLog {
    pub fn create(dir: &Path, label: &str, timestamps: bool) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (y, mo, d, h, mi, s) = civil_from_epoch(now_secs());
        let safe: String = label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let path = dir.join(format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{safe}.log"));
        let file = crate::runner::permissions::open_append(&path)?;
        Ok(Self {
            file,
            path,
            timestamps,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write_raw(&mut self, bytes: &[u8]) {
        let _ = self.file.write_all(bytes);
    }

    pub fn note(&mut self, msg: &str) {
        let line = if self.timestamps {
            let (_, _, _, h, m, s) = civil_from_epoch(now_secs());
            format!("[{h:02}:{m:02}:{s:02}] port: {msg}\n")
        } else {
            format!("port: {msg}\n")
        };
        let _ = self.file.write_all(line.as_bytes());
    }
}

/// Reads at most the last `max_bytes` of a file.
pub fn read_tail(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if len > max_bytes {
        f.seek(SeekFrom::Start(len - max_bytes))?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pruning_keeps_the_newest_logs_and_only_touches_ours() {
        let d = tempfile::tempdir().unwrap();
        for n in ["20261201-100000-update.log", "20261202-100000-sync.log", "20261203-100000-emerge.log", "notes.log", "20261201-x.log"] {
            std::fs::write(d.path().join(n), "x").unwrap();
        }
        prune_session_logs(d.path(), 2);
        let mut left: Vec<String> = std::fs::read_dir(d.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["20261201-x.log", "20261202-100000-sync.log", "20261203-100000-emerge.log", "notes.log"]);
    }

    #[test]
    fn epoch_conversion() {
        assert_eq!(civil_from_epoch(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil_from_epoch(1_700_000_000), (2023, 11, 14, 22, 13, 20));
    }

    #[test]
    fn duration_format() {
        assert_eq!(fmt_duration(18 * 60 + 42), "00:18:42");
        assert_eq!(fmt_duration(3661), "01:01:01");
    }

    #[test]
    fn log_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let mut l = SessionLog::create(d.path(), "update world", false).unwrap();
        l.write_raw(b"raw \x1b[31mred\x1b[0m\n");
        l.note("hi");
        let t = std::fs::read_to_string(l.path()).unwrap();
        assert!(t.contains("\x1b[31mred"));
        assert!(t.contains("port: hi"));
    }
}
