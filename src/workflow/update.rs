use super::{CommandStep, Precheck, RunMode, Workflow};
use crate::backend::{emaint, emerge};
use crate::config::{BinpkgMode, Config};

pub const SYNC: &str = "Synchronize repositories";
pub const EIX: &str = "Refresh eix index";
pub const WORLD: &str = "Update @world";
pub const DEPCLEAN: &str = "Dependency cleanup";
pub const PRESERVED: &str = "Preserved library rebuild";

#[derive(Debug, Clone, Default)]
pub struct UpdateOptions {
    pub pretend: bool,
    pub no_clean: bool,
    pub with_bdeps: bool,
    pub binpkg: BinpkgMode,
    /// The repositories are fresh (see `sync_is_fresh`): no sync and eix refresh this time.
    pub skip_sync: bool,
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
