//! Privilege elevation from the dashboard: queue something that needs root, `port` re-runs that
//! queue through `sudo` (or `doas`) on the same terminal, then you are back in the dashboard.
//! `port` never reads, stores or forwards your password: the elevation tool asks for it itself, and
//! sudo's own timestamp means you are asked once per few minutes, not once per action.
//! Safety rules: never from a root process; the elevation tool is looked up only in fixed system
//! directories; the binary root is asked to run must be root-owned and not writable by anyone else
//! (so a user-writable copy cannot be swapped in between your keystroke and root's exec).
use crate::config::{BinpkgMode, Elevation};
use crate::errors::PortError;
use crate::runner::executor::{Executor, TRUSTED_BIN_DIRS};
use crate::ui::menu::MenuItem;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl MenuItem {
    /// Stable ids used on the (hidden) `queue` command line.
    pub fn id(self) -> &'static str {
        match self {
            MenuItem::Update => "update",
            MenuItem::Install => "install",
            MenuItem::Remove => "remove",
            MenuItem::Search => "search",
            MenuItem::Inspect => "inspect",
            MenuItem::History => "history",
            MenuItem::Maintenance => "maintenance",
            MenuItem::RawEmerge => "raw-emerge",
            MenuItem::UseFlags => "use",
            MenuItem::Variants => "variant",
            MenuItem::Overlays => "overlay",
            MenuItem::Updates => "updates",
            MenuItem::Exit => "exit",
        }
    }
    pub fn from_id(s: &str) -> Option<MenuItem> {
        crate::ui::menu::ITEMS.iter().map(|(m, _)| *m).find(|m| m.id() == s)
    }
    /// Actions that change the system need root; searching, inspecting and history do not.
    pub fn needs_root(self) -> bool {
        use crate::workflow::group::Kind;
        self.kind() == Kind::SystemChanging
    }
}

/// `exe` and every directory above it must be owned by root and not group/world-writable.
pub fn is_root_trusted(path: &Path) -> bool {
    let Ok(real) = std::fs::canonicalize(path) else { return false };
    let mut cur = Some(real.as_path());
    while let Some(p) = cur {
        let Ok(m) = std::fs::metadata(p) else { return false };
        if m.uid() != 0 || m.mode() & 0o022 != 0 {
            return false;
        }
        cur = p.parent();
    }
    true
}

pub fn find_in_system_dirs(name: &str) -> Option<PathBuf> {
    TRUSTED_BIN_DIRS.iter().map(|d| Path::new(d).join(name)).find(|p| p.is_file())
}

/// Builds the elevation command, or says exactly why it cannot be built.
pub fn plan(
    euid: u32,
    method: Elevation,
    exe: &Path,
    items: &[MenuItem],
    bin: BinpkgMode,
    find: &dyn Fn(&str) -> Option<PathBuf>,
    trusted: &dyn Fn(&Path) -> bool,
) -> Result<Plan, PortError> {
    if euid == 0 {
        return Err(PortError::Precondition("already running as root; no elevation needed".into()));
    }
    let tool = match method {
        Elevation::Sudo => "sudo",
        Elevation::Doas => "doas",
        Elevation::None => return Err(PortError::Precondition("elevation is switched off ([behavior] elevation = \"none\"); run `sudo port` yourself".into())),
    };
    let program = find(tool).ok_or_else(|| PortError::Precondition(format!("{tool} was not found in the system directories; install it or run `sudo port` from a root shell")))?;
    if !exe.is_absolute() || !trusted(exe) {
        return Err(PortError::Precondition(format!(
            "refusing to run {} as root: it (or a directory above it) is not root-owned or is writable by others. Install it first (`sudo ./install.sh`) and start `port` from /usr/local/bin",
            exe.display()
        )));
    }
    let mut args: Vec<String> = Vec::new();
    if method == Elevation::Sudo {
        args.push("--".into());
    }
    args.push(exe.display().to_string());
    args.push("queue".into());
    args.push(items.iter().map(|i| i.id()).collect::<Vec<_>>().join(","));
    args.push("--binpkg".into());
    args.push(bin.name().into());
    Ok(Plan { program, args })
}

/// Runs the plan on the real terminal and returns the exit status of the elevated `port`.
/// The elevation tool prompts for the password itself (we never see it).
pub fn run(exec: &Executor, p: &Plan) -> std::io::Result<i32> {
    Ok(exec.run_inherit(&p.program.display().to_string(), &p.args)?.code())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fnd(n: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/usr/bin/{n}")))
    }

    #[test]
    fn plan_shape_for_sudo_and_doas() {
        let it = [MenuItem::Update, MenuItem::Search];
        let p = plan(1000, Elevation::Sudo, Path::new("/usr/local/bin/port"), &it, BinpkgMode::Local, &fnd, &|_| true).unwrap();
        assert_eq!(p.program, PathBuf::from("/usr/bin/sudo"));
        assert_eq!(p.args, ["--", "/usr/local/bin/port", "queue", "update,search", "--binpkg", "local"]);
        let d = plan(1000, Elevation::Doas, Path::new("/usr/local/bin/port"), &it, BinpkgMode::default(), &fnd, &|_| true).unwrap();
        assert_eq!(d.program, PathBuf::from("/usr/bin/doas"));
        assert_eq!(d.args[0], "/usr/local/bin/port");
    }

    #[test]
    fn refuses_when_root_switched_off_missing_or_untrusted() {
        let it = [MenuItem::Update];
        let exe = Path::new("/usr/local/bin/port");
        assert!(plan(0, Elevation::Sudo, exe, &it, BinpkgMode::default(), &fnd, &|_| true).unwrap_err().to_string().contains("already running as root"));
        assert!(plan(1000, Elevation::None, exe, &it, BinpkgMode::default(), &fnd, &|_| true).unwrap_err().to_string().contains("switched off"));
        assert!(plan(1000, Elevation::Sudo, exe, &it, BinpkgMode::default(), &|_| None, &|_| true).unwrap_err().to_string().contains("not found"));
        let e = plan(1000, Elevation::Sudo, Path::new("/home/u/port/target/release/port"), &it, BinpkgMode::default(), &fnd, &|_| false).unwrap_err().to_string();
        assert!(e.contains("not root-owned") && e.contains("install.sh"), "{e}");
        assert!(plan(1000, Elevation::Sudo, Path::new("relative/port"), &it, BinpkgMode::default(), &fnd, &|_| true).is_err());
    }

    #[test]
    fn ids_roundtrip_and_root_needs() {
        for (m, _) in crate::ui::menu::ITEMS {
            assert_eq!(MenuItem::from_id(m.id()), Some(m));
        }
        assert!(MenuItem::Update.needs_root() && MenuItem::Install.needs_root() && MenuItem::Remove.needs_root());
        assert!(!MenuItem::Search.needs_root() && !MenuItem::Inspect.needs_root() && !MenuItem::History.needs_root());
        assert_eq!(MenuItem::from_id("bogus"), None);
    }

    #[test]
    fn trust_check_rejects_user_writable_locations() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("port");
        std::fs::write(&f, "x").unwrap();
        // /tmp is world-writable (sticky): nothing under it may be treated as root-trusted
        assert!(!is_root_trusted(&f));
        assert!(!is_root_trusted(Path::new("/nonexistent/port")));
    }
}
