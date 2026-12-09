use crate::config::BinpkgMode;
use crate::workflow::rebuild::{validate_flags, Mode, Override, Var};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "port", version = concat!(env!("CARGO_PKG_VERSION"), " \u{2014} Gentoo Portage frontend, not MacPorts"), about = "A friendly frontend for Gentoo's Portage", long_about = None)]
pub struct Cli {
    /// Use this configuration file instead of ~/.config/port/config.toml
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Never use the compact interface; show ordinary terminal output
    #[arg(long, global = true)]
    pub no_tui: bool,
    /// Resolve and preview only: print what would run and exit 0 without changing anything
    #[arg(long, global = true, alias = "check")]
    pub dry_run: bool,
    /// Machine-readable output for the read-only commands (search, updates, orphans, size, etc, why, history, check, doctor, world, stats, news, ...)
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Sync, update @world, clean dependencies, rebuild preserved libraries
    Update(UpdateArgs),
    /// Resolve package names and install them (alias: install)
    #[command(visible_alias = "install")]
    Emerge(InstallArgs),
    /// Deselect and remove packages safely
    Remove(RemoveArgs),
    /// Search available packages (needs eix)
    Search(SearchArgs),
    /// Show details about a package
    Info(InfoArgs),
    /// Show previous transactions
    History(HistoryArgs),
    /// Run read-only system health checks
    Check(CheckArgs),
    /// Dependency cleanup (default), or distfile / preserved-library maintenance
    Clean(CleanArgs),
    /// Synchronize repositories, refresh the eix index and port's index (--fast, --to-git)
    Sync(SyncArgs),
    /// Pass arguments straight to emerge, unmodified
    #[command(name = "raw-emerge", disable_help_flag = true, disable_version_flag = true, trailing_var_arg = true)]
    RawEmerge {
        #[arg(allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
    /// Find which installed package owns a file (read from the package database; no extra tools)
    Belongs { path: String },
    /// Review and apply (or revert) Portage's keyword/USE/license/mask suggestions
    Autounmask(AutounmaskArgs),
    /// Re-emerge an installed atom from source with requested/recorded flag overrides (unrelated to emerge's --rebuild-if-new-slot / --rebuild-if-new-rev); interactive when no flags given
    Rebuild(RebuildArgs),
    /// Check that the last `port rebuild` of a package really replaced it with the requested flags
    Verify(VerifyArgs),
    /// Binary package tools
    Binpkg {
        #[command(subcommand)]
        action: BinpkgAction,
    },
    /// Show the active configuration, or `config check [FILE]` to validate one offline
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Cumulative merge statistics from emerge.log
    Stats,
    /// Check the environment: Portage version, tools, config, directories, privileges
    Doctor {
        /// Print a paste-ready bug report instead: emerge --info, tool versions, failed log tail
        #[arg(long)]
        report: bool,
        /// Build log to include (default: the newest build.log under PORTAGE_TMPDIR)
        #[arg(long, requires = "report")]
        log: Option<std::path::PathBuf>,
    },
    /// Edit a file under /etc/portage like sudoedit: your editor as you, then a diff and y/N (needs root)
    Edit { file: String },
    /// GLSA security advisories affecting this system; --update updates the affected packages
    Security {
        /// Update the installed packages the advisories name (emerge --update --oneshot; asks first)
        #[arg(long)]
        update: bool,
    },
    /// A cow says moo
    Moo,
    /// One tip about port
    Tip,
    /// port's package index: rebuild it (root), or show whether it is fresh (--status)
    Index {
        /// Show where it is, its size and whether it is fresh; changes nothing
        #[arg(long)]
        status: bool,
    },
    /// Reinstall an earlier version of an installed package from a binary package in PKGDIR (no compiling)
    Rollback {
        /// Installed package: name or category/name
        package: String,
    },
    /// Print a shell completion script (subcommands, options and package names)
    Completions { shell: clap_complete::Shell },
    /// (internal) Package names for shell completion: bare names and category/name starting with PREFIX
    #[command(name = "__packages", hide = true)]
    Packages {
        /// Installed packages only
        #[arg(long)]
        installed: bool,
        #[arg(default_value = "")]
        prefix: String,
    },
    /// Print the man page (roff) to stdout
    Man,
    /// Advisory build-parallelism estimate from recorded runs (never edits any file)
    Tune(TuneArgs),
    /// (internal) Run dashboard actions by id, e.g. `queue update,search`; used when the dashboard re-runs a queue as root
    #[command(hide = true)]
    Queue(QueueArgs),
    /// List @world with installed version, slot and last build time (read-only)
    World,
    /// Say whether a package is in @world or only pulled in as a dependency (read-only)
    Why { atom: String },
    /// List unread Gentoo news items; `port news read` shows them in a pager and marks them read
    News {
        #[command(subcommand)]
        action: Option<NewsAction>,
    },
    /// Installed packages with a newer version, in a moment (eix; approximate: `update --pretend` is exact)
    Updates,
    /// Installed packages nothing needs (not in @world/@system, no dependent): a preview of depclean
    Orphans,
    /// Pending config updates (._cfg*) with a diff each; as root then runs dispatch-conf
    Etc,
    /// Biggest installed packages and the total per repository (from the vdb; read-only)
    Size {
        /// How many packages to list
        #[arg(long, default_value_t = 20)]
        top: usize,
    },
    /// Continue an interrupted emerge (emerge --resume), or skip the package it stopped at (--skipfirst)
    Resume {
        /// Skip the package the last run stopped at
        #[arg(long)]
        skipfirst: bool,
        /// Only show what is left (no root needed)
        #[arg(long, conflicts_with = "skipfirst")]
        list: bool,
    },
    /// Download sources first (emerge --fetchonly); with --build, then build with downloads disabled
    Fetch {
        /// Packages (names or atoms)
        packages: Vec<String>,
        /// Everything an @world update would build
        #[arg(long, conflicts_with = "packages")]
        world: bool,
        /// After fetching, build offline (fails instead of downloading anything)
        #[arg(long)]
        build: bool,
        /// Print a nightly systemd timer and a cron line (sync, then fetch --world); writes nothing
        #[arg(long, conflicts_with_all = ["packages", "world", "build"])]
        schedule: bool,
    },
    /// List, enable or disable overlays (eselect repository), then sync the enabled one
    Overlay {
        #[command(subcommand)]
        action: OverlayAction,
    },
    /// Show a package's USE flags, or set them: `port use vim +python -X` (marked, revertible package.use block)
    Use {
        package: String,
        /// Changes: +flag / flag to enable, -flag to disable
        #[arg(allow_hyphen_values = true)]
        changes: Vec<String>,
        /// Accept flags the package does not list
        #[arg(long)]
        force: bool,
    },
    /// Suggested CPU_FLAGS_* for this CPU (cpuid2cpuflags); never edits a file
    Cpuflags,
    /// Place a fix you have (unified diff) in /etc/portage/patches for the next build; list; remove
    Patch {
        #[command(subcommand)]
        action: PatchAction,
    },
    /// Build a package twice with two flag sets as binary packages, then pick one (and swap later)
    Variant(VariantArgs),
    /// Read-only diagnostics
    Debug {
        #[command(subcommand)]
        action: DebugAction,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Validate a config file offline (default: the active user config path)
    Check { file: Option<PathBuf> },
    /// Print the JSON Schema of the config file
    Schema,
}

#[derive(Subcommand, Debug)]
pub enum DebugAction {
    /// Show which vdb files hold the recorded build flags of an installed package
    Vdb { package: String },
}

#[derive(Args, Debug)]
pub struct QueueArgs {
    /// Comma-separated action ids (update, install, remove, search, inspect, history, maintenance, raw-emerge)
    pub items: String,
    #[arg(long, value_enum, default_value = "inherit")]
    pub binpkg: BinpkgMode,
}

#[derive(Args, Debug, Default)]
pub struct CheckArgs {
    /// Also run the slow scans (revdep-rebuild --pretend, eix-test-obsolete); takes a while
    #[arg(long)]
    pub full: bool,
}

#[derive(Args, Debug, Default)]
pub struct TuneArgs {
    /// fast | balanced | quiet
    #[arg(long, value_enum, default_value = "balanced")]
    pub profile: TuneProfile,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TuneProfile {
    Fast,
    #[default]
    Balanced,
    Quiet,
}

#[derive(Args, Debug)]
pub struct VerifyArgs {
    /// Package name or category/name
    pub package: String,
    /// Also consider rebuilds that never finished
    #[arg(long)]
    pub include_interrupted: bool,
}

#[derive(Args, Debug, Default)]
#[command(after_help = "EXAMPLES (a rebuild changes only the one package; make.conf is never touched):
  sudo port rebuild nvim                                  guided choices (optimization, CPU, LTO, extra flags)
  sudo port rebuild nvim --append-cflags='-g'             add debug symbols to the current CFLAGS
  sudo port rebuild nvim --append-cflags='-O3 -march=native' --append-cxxflags='-O3 -march=native'
  sudo port rebuild nvim --cflags='-O2 -pipe' --cxxflags='-O2 -pipe'     REPLACE the flags completely
  sudo port rebuild nvim --append-ldflags='-Wl,-O1'       linker flags
  sudo port rebuild alacritty --append-rustflags='-C target-cpu=native'   Rust packages use RUSTFLAGS, not CFLAGS
  port --dry-run rebuild nvim --append-cflags='-g'        preview only, nothing runs

TIPS: use quotes around values; --append-* adds to what the build uses now, --cflags replaces it;
later duplicate flags win (e.g. the last -O level). Check the result with `port verify <pkg>`.")]
pub struct RebuildArgs {
    /// Installed package: name, category/name, or exact atom
    pub package: String,
    /// Replace CFLAGS for this rebuild
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE", conflicts_with = "append_cflags")]
    pub cflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE", conflicts_with = "append_cxxflags")]
    pub cxxflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE", conflicts_with = "append_ldflags")]
    pub ldflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE", conflicts_with = "append_fflags")]
    pub fflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE", conflicts_with = "append_fcflags")]
    pub fcflags: Option<String>,
    /// Replace RUSTFLAGS (Rust packages only), e.g. '-C target-cpu=native'
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE", conflicts_with = "append_rustflags")]
    pub rustflags: Option<String>,
    /// Append to the effective CFLAGS (read with portageq)
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE")]
    pub append_cflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE")]
    pub append_cxxflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE")]
    pub append_ldflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE")]
    pub append_fflags: Option<String>,
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE")]
    pub append_fcflags: Option<String>,
    /// Append to RUSTFLAGS (Rust packages only), e.g. '-C target-cpu=native'
    #[arg(long, allow_hyphen_values = true, value_name = "VALUE")]
    pub append_rustflags: Option<String>,
    /// Allow --append-* to use the global flag value even if a package.env override for the
    /// target exists and its effective value cannot be read
    #[arg(long)]
    pub trust_global: bool,
}

impl RebuildArgs {
    /// Validated overrides in a stable order. Empty = none given (interactive mode).
    pub fn overrides(&self) -> Result<Vec<Override>, crate::errors::PortError> {
        let table: [(Var, &Option<String>, &Option<String>); 6] = [
            (Var::Cflags, &self.cflags, &self.append_cflags),
            (Var::Cxxflags, &self.cxxflags, &self.append_cxxflags),
            (Var::Ldflags, &self.ldflags, &self.append_ldflags),
            (Var::Fflags, &self.fflags, &self.append_fflags),
            (Var::Fcflags, &self.fcflags, &self.append_fcflags),
            (Var::Rustflags, &self.rustflags, &self.append_rustflags),
        ];
        let mut out = Vec::new();
        for (var, rep, app) in table {
            if let Some(v) = rep {
                out.push(Override { var, mode: Mode::Replace, value: validate_flags(var, v)? });
            }
            if let Some(v) = app {
                out.push(Override { var, mode: Mode::Append, value: validate_flags(var, v)? });
            }
        }
        Ok(out)
    }
}

#[derive(Subcommand, Debug)]
pub enum BinpkgAction {
    /// Read-only: show the binary package configuration Portage sees
    Status,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinpkgSource {
    Local,
    Remote,
}

/// Binary package policy flags (map directly to Portage's --usepkg family).
#[derive(Args, Debug, Default, Clone)]
pub struct BinpkgArgs {
    /// Policy: inherit | local (--usepkg) | remote (--getbinpkg) | local-only (--usepkgonly) | remote-only (--getbinpkgonly)
    #[arg(long = "binpkg", value_enum, value_name = "MODE", conflicts_with = "binpkg_only")]
    pub binpkg: Option<BinpkgMode>,
    /// Shorthand for the binaries-only policies: --binpkg-only local | remote
    #[arg(long = "binpkg-only", value_enum, value_name = "SOURCE")]
    pub binpkg_only: Option<BinpkgSource>,
}

impl BinpkgArgs {
    /// Per-command flags override the configured default.
    pub fn resolve(&self, configured: BinpkgMode) -> BinpkgMode {
        match (self.binpkg, self.binpkg_only) {
            (Some(m), _) => m,
            (None, Some(BinpkgSource::Local)) => BinpkgMode::LocalOnly,
            (None, Some(BinpkgSource::Remote)) => BinpkgMode::RemoteOnly,
            (None, None) => configured,
        }
    }
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct AutounmaskArgs {
    #[command(subcommand)]
    pub action: Option<AutounmaskAction>,
    /// Packages (names or atoms) to check without installing
    pub packages: Vec<String>,
    /// Same as `autounmask revert --all` (kept for older scripts)
    #[arg(long, hide = true, conflicts_with_all = ["packages", "list", "tidy"])]
    pub revert: bool,
    /// Same as `autounmask list`
    #[arg(long, hide = true, conflicts_with_all = ["packages", "tidy"])]
    pub list: bool,
    /// Same as `autounmask tidy`
    #[arg(long, hide = true, conflicts_with = "packages")]
    pub tidy: bool,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum AutounmaskAction {
    /// Show every entry port added under /etc/portage, with mode, creation time and build result (no root needed)
    List,
    /// Remove entries port added: by number (3 or #3), exact entry line, or category/package
    Revert {
        /// Entry numbers from `autounmask list`, exact entry lines, or category/package
        #[arg(required_unless_present = "all")]
        targets: Vec<String>,
        /// Remove every entry and block port added
        #[arg(long, conflicts_with = "targets")]
        all: bool,
    },
    /// Remove entries whose version is gone from every repository and is not installed
    Tidy,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum PatchAction {
    /// Show the patch, then (after confirmation) place it for the package's next build
    Add {
        package: String,
        file: PathBuf,
        /// Only for the installed version (patches/<cat>/<pn>-<version>/)
        #[arg(long)]
        this_version: bool,
    },
    /// Patches port placed, and other files under /etc/portage/patches
    List,
    /// Remove a patch port placed: number from `patch list`, its file, or category/package
    Remove { target: String },
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct VariantArgs {
    #[command(subcommand)]
    pub action: Option<VariantAction>,
    /// Installed package to build variants of
    pub package: Option<String>,
    /// Flags appended to CFLAGS/CXXFLAGS for variant a (quote them: --a '-O3 -march=native')
    #[arg(long = "a", allow_hyphen_values = true, value_name = "FLAGS")]
    pub a: Option<String>,
    /// Flags appended to CFLAGS/CXXFLAGS for variant b
    #[arg(long = "b", allow_hyphen_values = true, value_name = "FLAGS")]
    pub b: Option<String>,
    /// USE changes for variant a (e.g. '-X lto')
    #[arg(long, allow_hyphen_values = true, value_name = "USE")]
    pub a_use: Option<String>,
    /// USE changes for variant b
    #[arg(long, allow_hyphen_values = true, value_name = "USE")]
    pub b_use: Option<String>,
    /// Name of variant a
    #[arg(long, default_value = "a")]
    pub a_name: String,
    /// Name of variant b
    #[arg(long, default_value = "b")]
    pub b_name: String,
    /// Do not compare the two builds afterwards
    #[arg(long)]
    pub no_bench: bool,
    /// What to time instead of `<program> --version`; the first word is the variant's own program
    #[arg(long, value_name = "COMMAND")]
    pub bench_cmd: Option<String>,
    /// Timed runs per variant (default 20; 3 for programs slower than 0.5 s)
    #[arg(long)]
    pub runs: Option<usize>,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum VariantAction {
    /// Built variants, their flags and size; * marks the installed one
    List,
    /// Compare built variants (size, startup time, CPU time, peak RAM), then keep one
    Bench {
        package: String,
        #[arg(long, value_name = "COMMAND")]
        bench_cmd: Option<String>,
        #[arg(long)]
        runs: Option<usize>,
    },
    /// Install one variant from its binary package (also to swap)
    Pick { package: String, name: String },
    /// Delete the variants that are not installed (or one by name)
    Drop { package: String, name: Option<String> },
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum OverlayAction {
    /// Configured repositories with their installed-package counts (no root needed)
    List {
        /// List the overlays eselect repository can enable instead
        #[arg(long)]
        available: bool,
        /// Filter for --available
        query: Option<String>,
    },
    /// Enable overlays, sync them and refresh eix
    Enable {
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Disable overlays (files are kept); --remove also deletes them
    Disable {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewsAction {
    /// Show the unread items (eselect news read new) in a pager; they are marked read
    Read,
}

#[derive(Args, Debug, Default, Clone)]
pub struct UpdateArgs {
    /// Only show what would be updated (no root needed)
    #[arg(short, long)]
    pub pretend: bool,
    /// Skip dependency cleanup
    #[arg(long)]
    pub no_clean: bool,
    /// Also update build-time dependencies (--with-bdeps=y)
    #[arg(long)]
    pub with_bdeps: bool,
    /// Sync even when the repositories were synced recently ([update] min_sync_hours)
    #[arg(long)]
    pub sync: bool,
    /// Fast mode: fast sync, then one targeted emerge for the packages port's index shows a newer
    /// version for (no @world graph walk, no dependency cleanup)
    #[arg(long)]
    pub fast: bool,
    #[command(flatten)]
    pub bin: BinpkgArgs,
}

#[derive(Args, Debug)]
pub struct InstallArgs {
    /// Package names or atoms (category/name, =cat/pkg-1.0, @set)
    #[arg(required = true)]
    pub packages: Vec<String>,
    /// Show what would be merged without merging
    #[arg(short, long)]
    pub pretend: bool,
    /// Do not offer Portage's keyword/USE/licence/mask changes after a failed attempt
    #[arg(long)]
    pub no_autounmask: bool,
    /// Rebuild packages that are already installed (default: keep them, add to @world)
    #[arg(long)]
    pub reinstall: bool,
    /// Fast mode: parallel builds (--jobs) and installed packages' recorded dependencies
    #[arg(long)]
    pub fast: bool,
    #[command(flatten)]
    pub bin: BinpkgArgs,
}

#[derive(Args, Debug, Default, Clone)]
pub struct SyncArgs {
    /// Fast mode: offers to switch gentoo from rsync to git, skips the eix-update wait
    /// (it runs in the background) and refreshes port's index
    #[arg(long)]
    pub fast: bool,
    /// Switch the gentoo repository to git (shallow clone of the official mirror; signed commits verified)
    #[arg(long, conflicts_with = "to_rsync")]
    pub to_git: bool,
    /// Undo --to-git: back to rsync
    #[arg(long)]
    pub to_rsync: bool,
}

#[derive(Args, Debug)]
pub struct RemoveArgs {
    #[arg(required = true)]
    pub packages: Vec<String>,
    /// Only remove from the world file; do not depclean
    #[arg(long)]
    pub deselect_only: bool,
}

#[derive(Args, Debug)]
pub struct SearchArgs {
    pub query: String,
    /// Maximum number of results
    #[arg(short, long, default_value_t = 25)]
    pub limit: usize,
}

#[derive(Args, Debug)]
pub struct InfoArgs {
    pub package: String,
    /// Dependencies (equery depgraph)
    #[arg(short, long)]
    pub deps: bool,
    /// Reverse dependencies (equery depends)
    #[arg(short, long)]
    pub rdeps: bool,
    /// USE flags (equery uses)
    #[arg(short, long)]
    pub uses: bool,
    /// Installed files (equery files)
    #[arg(short, long)]
    pub files: bool,
}

#[derive(Args, Debug)]
pub struct HistoryArgs {
    #[arg(short, long, default_value_t = 20)]
    pub limit: usize,
    /// Use Portage's own log even when emlop is installed
    #[arg(long)]
    pub native: bool,
}

#[derive(Args, Debug, Default)]
pub struct CleanArgs {
    /// Clean obsolete distfiles (eclean-dist) instead of dependencies
    #[arg(long, conflicts_with_all = ["preserved", "logs", "binpkgs", "report"])]
    pub distfiles: bool,
    /// Rebuild packages that use preserved libraries instead of depclean
    #[arg(long, conflicts_with_all = ["logs", "binpkgs", "report"])]
    pub preserved: bool,
    /// Delete Portage build logs and elogs (lists the exact files first)
    #[arg(long, conflicts_with_all = ["binpkgs", "report"])]
    pub logs: bool,
    /// Clean obsolete binary packages (eclean-pkg)
    #[arg(long, conflicts_with = "report")]
    pub binpkgs: bool,
    /// Read-only report of every cleanup category with counts and allocated sizes
    #[arg(long)]
    pub report: bool,
    /// With --distfiles / --binpkgs: keep only files of installed versions (eclean --deep)
    #[arg(long)]
    pub deep: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("port").chain(a.iter().copied())).unwrap()
    }

    #[test]
    fn no_args_is_tui() {
        assert!(p(&[]).command.is_none());
    }

    #[test]
    fn install_alias_and_multi() {
        match p(&["install", "firefox", "mpv"]).command.unwrap() {
            Command::Emerge(a) => assert_eq!(a.packages, vec!["firefox", "mpv"]),
            c => panic!("{c:?}"),
        }
        match p(&["emerge", "=app-editors/vim-9.1.0", ">=dev-libs/foo-1"]).command.unwrap() {
            Command::Emerge(a) => assert_eq!(a.packages.len(), 2),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn update_flags() {
        match p(&["update", "--pretend", "--no-clean", "--with-bdeps"]).command.unwrap() {
            Command::Update(a) => assert!(a.pretend && a.no_clean && a.with_bdeps),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn raw_emerge_passes_everything() {
        match p(&["raw-emerge", "--help"]).command.unwrap() {
            Command::RawEmerge { args } => assert_eq!(args, vec!["--help"]),
            c => panic!("{c:?}"),
        }
        match p(&["raw-emerge", "-avuDN", "@world", "--version"]).command.unwrap() {
            Command::RawEmerge { args } => assert_eq!(args, vec!["-avuDN", "@world", "--version"]),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn binpkg_flags_parse_and_resolve() {
        use BinpkgMode::*;
        match p(&["emerge", "--binpkg", "local", "nvim"]).command.unwrap() {
            Command::Emerge(a) => {
                assert_eq!(a.packages, vec!["nvim"]);
                assert_eq!(a.bin.resolve(Remote), Local);
            }
            c => panic!("{c:?}"),
        }
        match p(&["emerge", "--binpkg-only", "remote", "nvim"]).command.unwrap() {
            Command::Emerge(a) => {
                assert_eq!(a.packages, vec!["nvim"]);
                assert_eq!(a.bin.resolve(Inherit), RemoteOnly);
            }
            c => panic!("{c:?}"),
        }
        match p(&["update", "--binpkg", "remote-only"]).command.unwrap() {
            Command::Update(a) => assert_eq!(a.bin.resolve(Inherit), RemoteOnly),
            c => panic!("{c:?}"),
        }
        match p(&["update"]).command.unwrap() {
            Command::Update(a) => assert_eq!(a.bin.resolve(Local), Local, "config default used"),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn contradictory_binpkg_flags_rejected() {
        assert!(Cli::try_parse_from(["port", "emerge", "--binpkg", "local", "--binpkg-only", "remote", "x"]).is_err());
        assert!(Cli::try_parse_from(["port", "update", "--binpkg", "bogus"]).is_err());
        assert!(Cli::try_parse_from(["port", "emerge", "--binpkg-only", "local-only", "x"]).is_err());
    }

    #[test]
    fn raw_emerge_binpkg_text_is_passthrough() {
        match p(&["raw-emerge", "--binpkg", "local", "--usepkg"]).command.unwrap() {
            Command::RawEmerge { args } => assert_eq!(args, vec!["--binpkg", "local", "--usepkg"]),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn rebuild_flags() {
        match p(&["rebuild", "media-libs/mesa", "--cflags", "-O3 -march=native -pipe", "--append-ldflags", "-Wl,-O1"]).command.unwrap() {
            Command::Rebuild(a) => {
                assert_eq!(a.package, "media-libs/mesa");
                let o = a.overrides().unwrap();
                assert_eq!(o.len(), 2);
                assert_eq!((o[0].var, o[0].mode), (Var::Cflags, Mode::Replace));
                assert_eq!((o[1].var, o[1].mode, o[1].value.as_str()), (Var::Ldflags, Mode::Append, "-Wl,-O1"));
            }
            c => panic!("{c:?}"),
        }
        match p(&["rebuild", "x/y"]).command.unwrap() {
            Command::Rebuild(a) => assert!(a.overrides().unwrap().is_empty()),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn rebuild_rejects_bad_input() {
        for bad in [
            &["rebuild", "x/y", "--cflags", "-O2", "--append-cflags", "-flto"][..],
            &["rebuild", "x/y", "--ldflags", "-a", "--append-ldflags", "-b"][..],
            &["rebuild", "x/y", "--cflags", "-O2", "--cflags", "-O3"][..],
            &["rebuild", "x/y", "--bogus", "1"][..],
            &["rebuild"][..],
        ] {
            assert!(Cli::try_parse_from(std::iter::once("port").chain(bad.iter().copied())).is_err(), "{bad:?}");
        }
        match p(&["rebuild", "x/y", "--cflags", "O3"]).command.unwrap() {
            Command::Rebuild(a) => assert!(a.overrides().is_err()),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn install_requires_packages() {
        assert!(Cli::try_parse_from(["port", "install"]).is_err());
    }

    #[test]
    fn global_flags() {
        let c = p(&["--no-tui", "--config", "/tmp/x.toml", "check"]);
        assert!(c.no_tui);
        assert_eq!(c.config.unwrap().to_str(), Some("/tmp/x.toml"));
    }
}
