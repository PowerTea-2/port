use crate::errors::PortError;
use serde::Deserialize;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// System-wide, root-owned, trusted configuration.
pub const SYSTEM_CONFIG: &str = "/etc/port/config.toml";

/// A trusted config must be owned by root and not writable by group or others.
fn check_trusted_file(p: &Path) -> Result<(), PortError> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).map_err(|e| PortError::Config(format!("{}: {e}", p.display())))?;
    if m.uid() != 0 || m.mode() & 0o022 != 0 {
        return Err(PortError::Config(format!("{} must be owned by root and not writable by group/others", p.display())));
    }
    Ok(())
}

/// Home directory of `$SUDO_USER` from the passwd database (never from `$HOME`).
fn sudo_user_home() -> Option<PathBuf> {
    let name = std::env::var("SUDO_USER").ok()?;
    let ok = !name.is_empty()
        && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        && name != "root";
    if !ok {
        return None;
    }
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: c is a valid NUL-terminated string; the returned pointer is read immediately.
    let pw = unsafe { libc::getpwnam(c.as_ptr()) };
    if pw.is_null() {
        return None;
    }
    // SAFETY: pw is non-null and pw_dir is a NUL-terminated string owned by libc.
    let dir = unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// How the dashboard gets root for actions that change the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Elevation {
    #[default]
    Sudo,
    Doas,
    /// Never elevate from the dashboard; start `port` with sudo yourself.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum BinpkgMode {
    /// Do not inject options; respect the user's Portage configuration
    #[default]
    Inherit,
    /// --usepkg
    Local,
    /// --getbinpkg
    Remote,
    /// --usepkgonly (never compile)
    LocalOnly,
    /// --getbinpkgonly (never compile)
    RemoteOnly,
}

impl BinpkgMode {
    pub const ALL: [BinpkgMode; 5] = [Self::Inherit, Self::Local, Self::Remote, Self::LocalOnly, Self::RemoteOnly];
    pub fn flag(self) -> Option<&'static str> {
        match self {
            Self::Inherit => None,
            Self::Local => Some("--usepkg"),
            Self::Remote => Some("--getbinpkg"),
            Self::LocalOnly => Some("--usepkgonly"),
            Self::RemoteOnly => Some("--getbinpkgonly"),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Local => "local",
            Self::Remote => "remote",
            Self::LocalOnly => "local-only",
            Self::RemoteOnly => "remote-only",
        }
    }
    pub fn is_only(self) -> bool {
        matches!(self, Self::LocalOnly | Self::RemoteOnly)
    }
    pub fn describe(self) -> String {
        match (self.flag(), self.is_only()) {
            (None, _) => "inherit (Portage configuration)".into(),
            (Some(f), true) => format!("{} ({f}) — binaries only, no compiling", self.name()),
            (Some(f), false) => format!("{} ({f}) — compiles when no suitable binary", self.name()),
        }
    }
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BinpkgConfig {
    pub mode: BinpkgMode,
}

pub const THEMES: &[&str] = &["catppuccin-mocha", "catppuccin-latte", "gentoo", "mono", "custom"];

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub theme: String,
    pub animations: bool,
    pub show_package_details: bool,
    pub show_recent_output: bool,
    pub compact_install: bool,
}
impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "catppuccin-mocha".into(),
            animations: true,
            show_package_details: true,
            show_recent_output: true,
            compact_install: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub sync: bool,
    pub eix_update: bool,
    pub deep: bool,
    pub newuse: bool,
    pub with_bdeps: bool,
    pub depclean: bool,
    pub preserved_rebuild: bool,
    /// Use --changed-use instead of --newuse (ignores IUSE-only changes; usually far fewer rebuilds).
    pub changed_use: bool,
    /// Pass --keep-going: skip a failing package and continue with the rest.
    pub keep_going: bool,
    /// Pass --backtrack=N (Portage default is 10); raise it for hard dependency graphs.
    pub backtrack: Option<u32>,
    /// `port update` skips the sync when every repository synced less than this many hours ago
    /// (0 = always sync; `port update --sync` and `port sync` always sync).
    pub min_sync_hours: u32,
}
impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            sync: true,
            eix_update: true,
            deep: true,
            newuse: true,
            with_bdeps: false,
            depclean: true,
            preserved_rebuild: true,
            changed_use: false,
            keep_going: false,
            backtrack: None,
            min_sync_hours: 12,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ResolverConfig {
    pub use_eix: bool,
    pub fuzzy_matching: bool,
    pub fuzzy_distance: u8,
    pub auto_select_exact: bool,
}
impl Default for ResolverConfig {
    fn default() -> Self {
        Self {
            use_eix: true,
            fuzzy_matching: true,
            fuzzy_distance: 2,
            auto_select_exact: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub quiet_build: bool,
    pub save_session_logs: bool,
    pub timestamps: bool,
    /// Keep the newest N session logs (0 = keep all).
    pub keep_session_logs: usize,
}
impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            quiet_build: true,
            save_session_logs: true,
            timestamps: true,
            keep_session_logs: 100,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BehaviorConfig {
    pub stop_on_failure: bool,
    pub confirm_removals: bool,
    /// `port raw-emerge` adds --ask to mutating commands that have neither --ask nor --pretend.
    pub auto_ask: bool,
    /// sudo | doas | none: how the dashboard asks for root (the tool prompts for the password itself).
    pub elevation: Elevation,
    /// Offer to apply Portage's autounmask suggestions (always shown and confirmed first).
    pub autounmask: bool,
}
impl Default for BehaviorConfig {
    fn default() -> Self {
        Self {
            stop_on_failure: true,
            confirm_removals: true,
            auto_ask: true,
            elevation: Elevation::Sudo,
            autounmask: true,
        }
    }
}

/// Filesystem locations; overridable for unusual systems and for tests.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PathsConfig {
    pub vdb: PathBuf,
    pub eix_cache: PathBuf,
    pub repos_dir: PathBuf,
    pub portage_tmpdir: PathBuf,
    pub emerge_log: PathBuf,
    pub etc_dir: PathBuf,
    pub preserved_libs_registry: PathBuf,
    pub world_file: PathBuf,
    /// Portage's resume list (`emerge --resume`), JSON.
    pub mtimedb: PathBuf,
    /// Binary packages of `port variant` builds, one PKGDIR per variant.
    pub variants_dir: PathBuf,
    pub distdir: PathBuf,
    pub pkgdir: PathBuf,
    pub log_dir: PathBuf,
    pub boot_dir: PathBuf,
    pub src_dir: PathBuf,
    /// Lock directory for `port edit`.
    pub run_dir: PathBuf,
    /// Where port keeps its own state (rebuild journal). Default: $XDG_STATE_HOME/port
    pub state_dir: Option<PathBuf>,
    /// port's package index (written by root, read by everyone); `""` turns it off.
    pub index: Option<PathBuf>,
    /// Portage's generated metadata for repositories without a metadata cache.
    pub edb_dep: PathBuf,
}

impl PathsConfig {
    /// `state_dir`, or the default: /var/lib/port as root, $XDG_STATE_HOME/port otherwise.
    pub fn state_dir_or_default(&self) -> PathBuf {
        self.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir)
    }
}
impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            vdb: "/var/db/pkg".into(),
            eix_cache: "/var/cache/eix/portage.eix".into(),
            repos_dir: "/var/db/repos".into(),
            portage_tmpdir: "/var/tmp/portage".into(),
            emerge_log: "/var/log/emerge.log".into(),
            etc_dir: "/etc".into(),
            preserved_libs_registry: "/var/lib/portage/preserved_libs_registry".into(),
            world_file: "/var/lib/portage/world".into(),
            mtimedb: "/var/cache/edb/mtimedb".into(),
            variants_dir: "/var/cache/port/variants".into(),
            distdir: "/var/cache/distfiles".into(),
            pkgdir: "/var/cache/binpkgs".into(),
            log_dir: "/var/log/portage".into(),
            boot_dir: "/boot".into(),
            src_dir: "/usr/src".into(),
            run_dir: "/run/port".into(),
            state_dir: None,
            // test builds: only where a test asks for one, never the real file
            index: if cfg!(feature = "test-shims") { None } else { Some("/var/cache/port/index.bin".into()) },
            edb_dep: "/var/cache/edb/dep".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryConfig {
    /// Rotate history.jsonl into history.jsonl.1 when it reaches this size.
    pub max_bytes: u64,
}
impl Default for HistoryConfig {
    fn default() -> Self {
        Self { max_bytes: crate::workflow::journal::DEFAULT_MAX_BYTES }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PreflightConfig {
    /// Read-only startup checks (news, config updates, disk space, ...). Never runs for raw-emerge etc.
    pub enabled: bool,
    /// Per-task timeout in seconds; a slow task reports "unavailable".
    pub timeout_secs: u64,
}
impl Default for PreflightConfig {
    fn default() -> Self {
        Self { enabled: true, timeout_secs: 5 }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct InterfaceConfig {
    /// Mouse clicks and wheel in addition to the keyboard (Shift+click still selects text).
    pub mouse: bool,
    /// Larry the Cow on the dashboard.
    pub larry: bool,
    /// notify-send after builds longer than 10 minutes.
    pub notify: bool,
}
impl Default for InterfaceConfig {
    fn default() -> Self {
        Self { mouse: true, larry: true, notify: false }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct TuningConfig {
    /// Opt-in: while an emerge launched by port runs, sample load/memory/PSI minima and peaks and
    /// append one record per run to tuning.jsonl. Off by default; nothing is written when off.
    pub collect: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AutounmaskConfig {
    /// "version" (exactly what Portage proposes) or "package" (`cat/pkg ~arch`: follow testing
    /// for that package, so a version bump needs no new change). `**` entries stay versioned.
    pub keywords: crate::workflow::autounmask::KeywordScope,
    /// Apply routine changes (~arch keywords, USE, licences) without asking; they are still shown.
    /// package.mask unmasks and `**` keywords are always confirmed. Only honoured from the
    /// root-owned /etc/port/config.toml when running under sudo.
    pub auto_apply: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct InstallConfig {
    /// `--noreplace`: packages that are already installed are added to @world, not rebuilt
    /// (`port install --reinstall` rebuilds them anyway).
    pub noreplace: bool,
    /// After a failure, explain Portage's output in plain words and offer safe retries.
    pub explain_failures: bool,
}
impl Default for InstallConfig {
    fn default() -> Self {
        Self { noreplace: true, explain_failures: true }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct SchedulerConfig {
    /// Let read-only queries run while a merge/unmerge runs (Portage's readers take no lock).
    /// false: merges wait for running queries, and queries wait for merges.
    pub read_during_merge: bool,
}
impl Default for SchedulerConfig {
    fn default() -> Self {
        Self { read_during_merge: true }
    }
}

/// Who sudo trusts. Only the root-owned system config may set this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SudoPolicy {
    /// Every sudo user is trusted completely (raw-emerge and edit allowed).
    #[default]
    Full,
    /// Under sudo: user configs are ignored, raw-emerge and edit are refused.
    Restricted,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityConfig {
    pub sudo: SudoPolicy,
}

impl SecurityConfig {
    /// True when `op` must be refused: restricted policy and running as root via sudo.
    pub fn refuses_under_sudo(&self, euid: u32, sudo_user: bool) -> bool {
        self.sudo == SudoPolicy::Restricted && euid == 0 && sudo_user
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub security: SecurityConfig,
    pub ui: UiConfig,
    pub update: UpdateConfig,
    pub resolver: ResolverConfig,
    pub output: OutputConfig,
    pub behavior: BehaviorConfig,
    pub paths: PathsConfig,
    pub binpkg: BinpkgConfig,
    pub history: HistoryConfig,
    pub preflight: PreflightConfig,
    pub tuning: TuningConfig,
    pub interface: InterfaceConfig,
    pub autounmask: AutounmaskConfig,
    pub install: InstallConfig,
    pub scheduler: SchedulerConfig,
}

impl Config {
    pub fn default_path() -> Option<PathBuf> {
        if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(x).join("port/config.toml"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".config/port/config.toml"))
    }

    pub fn parse(text: &str) -> Result<Config, PortError> {
        let cfg: Config = toml::from_str(text).map_err(|e| PortError::Config(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Non-root: explicit path (`--config`), `$PORT_CONFIG`, or the default user path.
    /// Root (sudo): `/etc/port/config.toml` is trusted; the invoking user's config (or `--config`)
    /// is untrusted input: its `[paths]` are ignored and the rest is declarative only. `$PORT_CONFIG`
    /// and `$XDG_CONFIG_HOME` are ignored for root: both are controlled by the invoking user.
    pub fn load(explicit: Option<&Path>) -> Result<Config, PortError> {
        #[allow(unused_mut)]
        let mut cfg = Self::load_inner(explicit)?;
        // Test builds only (feature `test-shims`): keep end-to-end tests out of the real state dir.
        #[cfg(feature = "test-shims")]
        if let Some(d) = std::env::var_os("PORT_TEST_STATE_DIR") {
            cfg.paths.state_dir = Some(d.into());
        }
        if cfg.paths.index.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            cfg.paths.index = None;
        }
        Ok(cfg)
    }

    fn load_inner(explicit: Option<&Path>) -> Result<Config, PortError> {
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if euid == 0 {
            let user = match explicit {
                Some(p) => Some((p.to_path_buf(), true)),
                None => sudo_user_home().map(|h| (h.join(".config/port/config.toml"), false)),
            };
            return Self::load_layered(Some(Path::new(SYSTEM_CONFIG)), user.as_ref().map(|(p, r)| (p.as_path(), *r)), true);
        }
        let env_path = std::env::var_os("PORT_CONFIG").map(PathBuf::from);
        let (path, required) = match (explicit, env_path) {
            (Some(p), _) => (Some(p.to_path_buf()), true),
            (None, Some(p)) => (Some(p), true),
            (None, None) => (Self::default_path(), false),
        };
        let Some(path) = path else {
            return Ok(Config::default());
        };
        Self::load_layered(None, Some((&path, required)), false)
    }

    /// `system`: trusted file (optional). `user`: (path, must_exist), untrusted when `untrusted_user`.
    /// The user file is overlaid section by section on the system file.
    pub fn load_layered(system: Option<&Path>, user: Option<(&Path, bool)>, untrusted_user: bool) -> Result<Config, PortError> {
        Self::load_layered_checked(system, user, untrusted_user, &check_trusted_file)
    }

    /// `load_layered` with the system-file trust check supplied (tests run as any user).
    fn load_layered_checked(
        system: Option<&Path>,
        user: Option<(&Path, bool)>,
        untrusted_user: bool,
        check_trusted: &dyn Fn(&Path) -> Result<(), PortError>,
    ) -> Result<Config, PortError> {
        let read = |p: &Path, required: bool| -> Result<Option<String>, PortError> {
            match std::fs::read_to_string(p) {
                Ok(t) => Ok(Some(t)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => Ok(None),
                Err(e) => Err(PortError::Config(format!("{}: {}", p.display(), e))),
            }
        };
        let table = |p: &Path, t: &str| -> Result<toml::Table, PortError> {
            toml::from_str::<toml::Table>(t).map_err(|e| PortError::Config(format!("{}: {}", p.display(), e)))
        };
        let mut merged = toml::Table::new();
        if let Some(sp) = system {
            if let Some(t) = read(sp, false)? {
                check_trusted(sp)?;
                merged = table(sp, &t)?;
                Self::parse(&t).map_err(|e| PortError::Config(format!("{}: {}", sp.display(), e)))?;
            }
        }
        let restricted = merged.get("security").and_then(|s| s.get("sudo")).and_then(|v| v.as_str()) == Some("restricted");
        let user = if untrusted_user && restricted { None } else { user };
        if let Some((up, required)) = user {
            if let Some(t) = read(up, required)? {
                let mut user_table = table(up, &t)?;
                Self::parse(&t).map_err(|e| PortError::Config(format!("{}: {}", up.display(), e)))?;
                if untrusted_user {
                    // Paths decide where root writes, security decides what sudo allows:
                    // only the root-owned system config may set them.
                    for section in ["paths", "security"] {
                        if user_table.remove(section).is_some() {
                            eprintln!("note: [{section}] in {} is ignored when port runs as root; set it in {SYSTEM_CONFIG}", up.display());
                        }
                    }
                    let text = toml::to_string(&user_table).map_err(|e| PortError::Config(e.to_string()))?;
                    Self::parse(&text)?.validate_untrusted().map_err(|e| PortError::Config(format!("{}: {}", up.display(), e)))?;
                }
                for (k, v) in user_table {
                    match (merged.get_mut(&k), v) {
                        (Some(toml::Value::Table(a)), toml::Value::Table(b)) => a.extend(b),
                        (_, v) => {
                            merged.insert(k, v);
                        }
                    }
                }
            }
        }
        let text = toml::to_string(&merged).map_err(|e| PortError::Config(e.to_string()))?;
        Self::parse(&text)
    }

    /// Config read by a root process from a user-writable location is declarative only.
    /// There are no command or executable keys (unknown keys are rejected at parse time);
    /// `[paths]` and `[security]` are dropped before this check; auto-applying unmasks is refused.
    pub fn validate_untrusted(&self) -> Result<(), PortError> {
        if self.autounmask.auto_apply {
            return Err(PortError::Config(
                "autounmask.auto_apply is not allowed in a user-writable config used under sudo (set it in /etc/port/config.toml)".into(),
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), PortError> {
        if !THEMES.contains(&self.ui.theme.as_str()) {
            return Err(PortError::Config(format!(
                "ui.theme '{}' is unknown (available: {})",
                self.ui.theme,
                THEMES.join(", ")
            )));
        }
        if self.resolver.fuzzy_distance > 5 {
            return Err(PortError::Config(
                "resolver.fuzzy_distance must be between 0 and 5".into(),
            ));
        }
        Ok(())
    }

    pub fn to_toml_like(&self) -> String {
        format!(
            "[ui]\ntheme = {:?}\nanimations = {}\nshow_package_details = {}\nshow_recent_output = {}\ncompact_install = {}\n\n\
             [update]\nsync = {}\neix_update = {}\ndeep = {}\nnewuse = {}\nwith_bdeps = {}\ndepclean = {}\npreserved_rebuild = {}\nchanged_use = {}\nkeep_going = {}\nmin_sync_hours = {}\n\n\
             [resolver]\nuse_eix = {}\nfuzzy_matching = {}\nfuzzy_distance = {}\nauto_select_exact = {}\n\n\
             [output]\nquiet_build = {}\nsave_session_logs = {}\ntimestamps = {}\nkeep_session_logs = {}\n\n\
             [behavior]\nstop_on_failure = {}\nconfirm_removals = {}\nautounmask = {}\n\n[autounmask]\nkeywords = {:?}\nauto_apply = {}\n\n[install]\nnoreplace = {}\nexplain_failures = {}\n\n[scheduler]\nread_during_merge = {}\n\n[binpkg]\nmode = {:?}\n\n[history]\nmax_bytes = {}\n",
            self.ui.theme, self.ui.animations, self.ui.show_package_details, self.ui.show_recent_output,
            self.ui.compact_install, self.update.sync, self.update.eix_update, self.update.deep,
            self.update.newuse, self.update.with_bdeps, self.update.depclean, self.update.preserved_rebuild, self.update.changed_use, self.update.keep_going, self.update.min_sync_hours,
            self.resolver.use_eix, self.resolver.fuzzy_matching, self.resolver.fuzzy_distance,
            self.resolver.auto_select_exact, self.output.quiet_build, self.output.save_session_logs,
            self.output.timestamps, self.output.keep_session_logs, self.behavior.stop_on_failure, self.behavior.confirm_removals, self.behavior.autounmask,
            match self.autounmask.keywords { crate::workflow::autounmask::KeywordScope::Version => "version", crate::workflow::autounmask::KeywordScope::Package => "package" },
            self.autounmask.auto_apply, self.install.noreplace, self.install.explain_failures, self.scheduler.read_during_merge, self.binpkg.mode.name(), self.history.max_bytes
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn parses_spec_example() {
        let c = Config::parse(
            "[ui]\ntheme=\"catppuccin-mocha\"\n[update]\nwith_bdeps=true\n[resolver]\nfuzzy_distance=1\n",
        )
        .unwrap();
        assert!(c.update.with_bdeps);
        assert_eq!(c.resolver.fuzzy_distance, 1);
        assert!(c.update.sync);
    }

    #[test]
    fn binpkg_mode_default_and_parse() {
        assert_eq!(Config::default().binpkg.mode, BinpkgMode::Inherit);
        assert_eq!(Config::parse("[binpkg]\nmode=\"remote-only\"").unwrap().binpkg.mode, BinpkgMode::RemoteOnly);
        let e = Config::parse("[binpkg]\nmode=\"fast\"").unwrap_err().to_string();
        assert!(e.contains("fast") && e.contains("remote-only"), "{e}");
        assert!(Config::parse("[binpkg]\nmod=\"local\"").is_err());
    }

    #[test]
    fn untrusted_config_cannot_redirect_paths_or_add_commands() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("user.toml");
        let load = |text: &str| {
            std::fs::write(&f, text).unwrap();
            Config::load_layered(None, Some((&f, true)), true)
        };
        // [paths] and [security] from a user config are ignored under sudo, whatever they say
        for p in ["state_dir=\"/var/tmp/x\"", "state_dir=\"/home/u/state\"", "emerge_log=\"/tmp/x\"", "log_dir=\"/var/tmp/l\""] {
            let c = load(&format!("[paths]\n{p}\n[ui]\ntheme=\"mono\"\n")).unwrap();
            assert_eq!(c.paths, PathsConfig::default(), "{p}");
            assert_eq!(c.ui.theme, "mono", "the rest still applies");
        }
        assert_eq!(load("[security]\nsudo=\"full\"\n").unwrap().security, SecurityConfig::default());
        // the same file is honoured for the user's own (non-root) runs
        let own = Config::load_layered(None, Some((&f, true)), false).unwrap();
        assert_eq!(own.security.sudo, SudoPolicy::Full);
        std::fs::write(&f, "[paths]\nstate_dir=\"/home/u/state\"\n").unwrap();
        let own = Config::load_layered(None, Some((&f, true)), false).unwrap();
        assert_eq!(own.paths.state_dir.as_deref(), Some(Path::new("/home/u/state")));
        // command-like keys are unknown keys, rejected outright
        assert!(load("emerge_bin=\"/tmp/evil\"\n").is_err());
        assert!(load("[paths]\nemerge=\"/tmp/evil\"\n").is_err());
        assert!(load("[output]\nhook=\"rm -rf /\"\n").is_err());
        assert!(load("[autounmask]\nauto_apply=true\n").is_err());
    }

    #[test]
    fn restricted_sudo_ignores_user_config() {
        let d = tempfile::tempdir().unwrap();
        let (sys, usr) = (d.path().join("sys.toml"), d.path().join("usr.toml"));
        std::fs::write(&sys, "[security]\nsudo=\"restricted\"\n").unwrap();
        std::fs::write(&usr, "[ui]\ntheme=\"mono\"\n").unwrap();
        let ok = |_: &Path| Ok(());
        let c = Config::load_layered_checked(Some(&sys), Some((&usr, true)), true, &ok).unwrap();
        assert_eq!(c.security.sudo, SudoPolicy::Restricted);
        assert_ne!(c.ui.theme, "mono", "user config not read");
        assert!(c.security.refuses_under_sudo(0, true));
        assert!(!c.security.refuses_under_sudo(0, false), "plain root login");
        assert!(!c.security.refuses_under_sudo(1000, true));
        assert!(!SecurityConfig::default().refuses_under_sudo(0, true), "full is the default");
        // full: the user config applies (minus paths/security)
        std::fs::write(&sys, "[security]\nsudo=\"full\"\n").unwrap();
        assert_eq!(Config::load_layered_checked(Some(&sys), Some((&usr, true)), true, &ok).unwrap().ui.theme, "mono");
        assert!(Config::parse("[security]\nsudo=\"sometimes\"\n").is_err());
    }

    #[test]
    fn user_config_overlays_system_config_per_section() {
        let d = tempfile::tempdir().unwrap();
        let (sys, usr) = (d.path().join("sys.toml"), d.path().join("usr.toml"));
        std::fs::write(&sys, "[paths]\nstate_dir=\"/var/lib/port\"\n[ui]\ntheme=\"mono\"\nanimations=false\n").unwrap();
        std::fs::write(&usr, "[ui]\nanimations=true\n").unwrap();
        // Ownership is checked separately (system_config_must_be_root_owned); here only merging.
        let c = Config::load_layered_checked(Some(&sys), Some((&usr, true)), true, &|_| Ok(())).unwrap();
        assert_eq!(c.paths.state_dir.as_deref(), Some(Path::new("/var/lib/port")));
        assert_eq!(c.ui.theme, "mono");
        assert!(c.ui.animations);
    }

    #[test]
    fn system_config_must_be_root_owned() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let sys = d.path().join("sys.toml");
        std::fs::write(&sys, "[ui]\ntheme=\"mono\"\n").unwrap();
        std::fs::set_permissions(&sys, std::fs::Permissions::from_mode(0o644)).unwrap();
        let root = unsafe { libc::geteuid() } == 0;
        assert_eq!(Config::load_layered(Some(&sys), None, true).is_ok(), root, "a file owned by uid != 0 is refused");
        std::fs::set_permissions(&sys, std::fs::Permissions::from_mode(0o666)).unwrap();
        let e = Config::load_layered(Some(&sys), None, true).unwrap_err().to_string();
        assert!(e.contains("must be owned by root"), "{e}");
    }

    #[test]
    fn example_config_parses_and_matches_defaults() {
        let text = include_str!("../contrib/config.example.toml");
        assert_eq!(Config::parse(text).unwrap(), Config::default());
        Config::parse(text).unwrap().validate_untrusted().unwrap();
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::parse("[ui]\ntheme=\"neon\"").is_err());
        assert!(Config::parse("[resolver]\nfuzzy_distance=9").is_err());
        assert!(Config::parse("[update]\nsynk=true").is_err());
    }
}
