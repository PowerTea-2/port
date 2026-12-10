use super::{CommandStep, Precheck, RunMode, Workflow};
use crate::backend::{emaint, emerge};
use crate::config::{BinpkgMode, Config};

pub const SYNC: &str = "Synchronize repositories";
pub const EIX: &str = "Refresh eix index";
pub const WORLD: &str = "Update @world";
pub const DEPCLEAN: &str = "Dependency cleanup";
pub const PRESERVED: &str = "Preserved library rebuild";
pub const FAST: &str = "Update installed packages (fast)";

/// Parallel builds for fast mode: `--jobs` and the load limit that goes with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Jobs {
    pub jobs: usize,
    pub load: usize,
}

impl Jobs {
    /// A quarter of the CPUs, at most one job per 8 GiB of RAM, 1 to 4; load limit = CPUs.
    pub fn auto(cpus: usize, mem_kib: u64) -> Jobs {
        let by_mem = usize::try_from(mem_kib / (8 * 1024 * 1024)).unwrap_or(usize::MAX);
        Jobs { jobs: (cpus / 4).min(by_mem).clamp(1, 4), load: cpus.max(1) }
    }

    /// The machine this runs on.
    pub fn here() -> Jobs {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mem = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|t| t.lines().find_map(|l| l.strip_prefix("MemTotal:").and_then(|v| v.split_whitespace().next()?.parse().ok())))
            .unwrap_or(0);
        Jobs::auto(cpus, mem)
    }

    /// The emerge options (none for a single job).
    pub fn args(self) -> Vec<String> {
        if self.jobs > 1 {
            vec![format!("--jobs={}", self.jobs), format!("--load-average={}", self.load)]
        } else {
            Vec::new()
        }
    }
}

/// Emerge options fast mode adds: installed packages' dependencies as recorded at build time
/// (no re-reading of their ebuilds), and parallel builds.
pub fn fast_args(jobs: Jobs, pretend: bool) -> Vec<String> {
    let mut a = vec!["--dynamic-deps=n".to_string()];
    if !pretend {
        a.extend(jobs.args());
    }
    a
}

/// `port update --fast`: one targeted emerge for the packages the index says have a newer
/// version (no @world graph walk), then the preserved-library rebuild. No dependency cleanup.
pub fn build_fast(cfg: &Config, opts: &UpdateOptions, targets: &[String], jobs: Jobs) -> Workflow {
    let mut args: Vec<String> = vec![if opts.pretend { "--pretend" } else { "--ask" }.into(), "--verbose".into(), "--update".into(), "--oneshot".into()];
    if cfg.update.changed_use {
        args.push("--changed-use".into());
    } else if cfg.update.newuse {
        args.push("--newuse".into());
    }
    if cfg.update.keep_going {
        args.push("--keep-going".into());
    }
    emerge::push_binpkg(&mut args, opts.binpkg);
    if opts.with_bdeps || cfg.update.with_bdeps {
        args.push("--with-bdeps=y".into());
    }
    if cfg.output.quiet_build && !opts.pretend {
        args.push("--quiet-build=y".into());
    }
    args.extend(fast_args(jobs, opts.pretend));
    args.extend(targets.iter().cloned());
    let mut step = CommandStep::new(FAST, "emerge", args).note(&format!("Binary packages: {}", opts.binpkg.describe()));
    if !opts.pretend {
        step = step.root().mode(RunMode::Progress);
    }
    let mut wf = Workflow {
        name: "Fast update".into(),
        invocation: if opts.pretend { "update --fast --pretend".into() } else { "update --fast".into() },
        steps: vec![step],
        stop_on_failure: cfg.behavior.stop_on_failure,
    };
    if !opts.pretend && cfg.update.preserved_rebuild {
        wf.steps.push(
            CommandStep::new(PRESERVED, "emerge", emerge::preserved_rebuild(cfg.output.quiet_build))
                .root()
                .mode(RunMode::Progress)
                .after(FAST)
                .precheck(Precheck {
                    program: "emerge".into(),
                    arguments: emerge::preserved_preview(),
                    skip_if_contains: vec!["nothing to merge".into(), "no packages to merge".into()],
                    show_output: false,
                }),
        );
    }
    wf
}

#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub pretend: bool,
    pub no_clean: bool,
    pub with_bdeps: bool,
    pub binpkg: BinpkgMode,
    /// The repositories are fresh (see `sync_is_fresh`): no sync and eix refresh this time.
    pub skip_sync: bool,
}

/// The sync alone (`port sync`): emaint sync, plus eix-update unless `eix` is false (fast mode
/// refreshes eix in the background instead).
pub fn build_sync(cfg: &Config, tools: &Tools, eix: bool) -> Workflow {
    let mut cfg = cfg.clone();
    cfg.update.sync = true;
    cfg.update.eix_update &= eix;
    let mut wf = build(&cfg, &UpdateOptions::default(), tools);
    wf.name = "Sync".into();
    wf.invocation = "sync".into();
    wf.steps.retain(|s| s.name == SYNC || s.name == EIX);
    wf
}

/// Fast sync: the same repositories (`emerge --sync` syncs those `emaint sync --auto` does), up to
/// `jobs` at a time through Portage's own sync scheduler (masters before the repositories that use
/// them; postsync hooks once at the end). A Portage that does not schedule syncs in parallel
/// ignores `--jobs` and syncs them one by one.
pub fn build_sync_fast(cfg: &Config, jobs: usize) -> Workflow {
    let mut args = vec!["--sync".to_string()];
    if jobs > 1 {
        args.push(format!("--jobs={jobs}"));
    }
    Workflow {
        name: "Sync".into(),
        invocation: "sync --fast".into(),
        steps: vec![CommandStep::new(SYNC, "emerge", args).root().mode(RunMode::Summarized)],
        stop_on_failure: cfg.behavior.stop_on_failure,
    }
}

/// Seconds since the least recently synced repository (of those `emaint sync --auto` syncs) was
/// synced, from emerge.log. None when unknown.
pub fn sync_age(cfg: &Config) -> Option<u64> {
    use crate::backend::repos;
    let names = repos::synced_names(std::path::Path::new(repos::DEFAULTS), &cfg.paths.etc_dir.join("portage"));
    crate::backend::emergelog::sync_age(&cfg.paths.emerge_log, &names, crate::runner::logging::now_secs_pub())
}

/// The sync age when it is below `[update] min_sync_hours` (the sync can be skipped).
pub fn sync_is_fresh(cfg: &Config) -> Option<u64> {
    let limit = u64::from(cfg.update.min_sync_hours) * 3600;
    sync_age(cfg).filter(|age| limit > 0 && *age < limit)
}

#[derive(Debug, Clone, Default)]
pub struct Tools {
    pub emaint: bool,
    /// A postsync hook already runs eix-update after each sync (eix installs one): then the
    /// separate "Refresh eix index" step would only do the same work twice.
    pub eix_by_sync_hook: bool,
}

pub fn build(cfg: &Config, opts: &UpdateOptions, tools: &Tools) -> Workflow {
    let mut wf = Workflow {
        name: "System update".into(),
        invocation: if opts.pretend { "update --pretend".into() } else { "update".into() },
        steps: Vec::new(),
        stop_on_failure: cfg.behavior.stop_on_failure,
    };
    if opts.pretend {
        wf.steps.push(CommandStep::new(
            WORLD,
            "emerge",
            emerge::world_update(&cfg.update, false, opts.with_bdeps, true, opts.binpkg),
        )
        .note(&format!("Binary packages: {}", opts.binpkg.describe())));
        return wf;
    }
    let sync_enabled = cfg.update.sync && !opts.skip_sync;
    if sync_enabled {
        let (prog, args) = emaint::sync_command(tools.emaint);
        // Sync output (and any postsync hook output, e.g. eix-update) goes to the session log;
        // a per-repository summary is printed.
        wf.steps.push(CommandStep::new(SYNC, &prog, args).root().mode(RunMode::Summarized));
        if cfg.update.eix_update && !tools.eix_by_sync_hook {
            wf.steps.push(CommandStep::new(EIX, "eix-update", vec![]).root().after(SYNC).optional().mode(RunMode::Summarized));
        }
    }
    wf.steps.push(
        CommandStep::new(
            WORLD,
            "emerge",
            emerge::world_update(&cfg.update, cfg.output.quiet_build, opts.with_bdeps, false, opts.binpkg),
        )
        .root()
        .note(&format!("Binary packages: {}", opts.binpkg.describe()))
        .mode(RunMode::Progress),
    );
    if cfg.update.depclean && !opts.no_clean {
        wf.steps.push(depclean_step(cfg).after(WORLD));
    }
    if cfg.update.preserved_rebuild {
        wf.steps.push(
            CommandStep::new(PRESERVED, "emerge", emerge::preserved_rebuild(cfg.output.quiet_build))
                .root()
                .mode(RunMode::Progress)
                .after(WORLD)
                .precheck(Precheck {
                    program: "emerge".into(),
                    arguments: emerge::preserved_preview(),
                    skip_if_contains: vec!["nothing to merge".into(), "no packages to merge".into()],
                    show_output: false,
                }),
        );
    }
    wf
}

/// Depclean: preview the proposed removals, ask us, then Portage asks again (--ask).
pub fn depclean_step(cfg: &Config) -> CommandStep {
    let mut s = CommandStep::new(DEPCLEAN, "emerge", emerge::depclean_ask())
        .root()
        .precheck(Precheck {
            program: "emerge".into(),
            arguments: emerge::depclean_preview(),
            skip_if_contains: vec![
                "no packages selected for removal".into(),
                "number to remove: 0".into(),
                "nothing to clean".into(),
            ],
            show_output: true,
        });
    if cfg.behavior.confirm_removals {
        s = s.confirm("Remove the packages listed above?");
    }
    s
}
