//! Command orchestration shared by the CLI and the interactive dashboard.
use crate::backend::eix::{index_state, stale_hint};
use crate::backend::optional::require_tool;
use crate::backend::{binpkg, vdb};
use crate::cli::{VerifyArgs, AutounmaskArgs, BinpkgAction, BinpkgArgs, Cli, CleanArgs, Command, HistoryArgs, InfoArgs, RemoveArgs, SearchArgs, UpdateArgs};
use crate::config::{BinpkgMode, Config};
use crate::errors::PortError;
use crate::resolver::eix::EixSource;
use crate::resolver::selection::{Prompter, StdioPrompter};
use crate::resolver::{is_atom, resolve_all, PackageSource, ResolverOptions, SearchMode, VdbSource};
use crate::runner::executor::Executor;
use crate::runner::logging::{default_session_dir, SessionLog};
use crate::runner::permissions::{effective_uid, require_root};
use crate::runner::pty::{run_headless, run_relay};
use crate::ui::{self, menu::MenuItem, UiMode};
#[cfg(feature = "tui")]
use crate::ui::{installation, theme::Theme};
use crate::entry::Frontend;
use crate::workflow::config_journal::{self, Mode};
use crate::workflow::{self, autounmask, cleanup, history, install, journal, rebuild, remove, update, verify, CommandStep, RunMode, StepOutcome, StepRunner, Workflow};
use anyhow::Result;
use std::io::IsTerminal;

mod autounmask_cmd;
mod fast;
mod install_cmd;
mod menu;
mod query;
mod rebuild_cmd;
mod run;
pub use autounmask_cmd::*;
pub use fast::*;
pub use install_cmd::*;
pub use menu::*;
pub use query::*;
pub use rebuild_cmd::*;
pub use run::*;

pub struct Ctx {
    pub cfg: Config,
    pub exec: Executor,
    pub euid: u32,
    pub no_tui: bool,
}

impl Ctx {
    pub fn new(cfg: Config, no_tui: bool) -> Self {
        crate::scheduler::set_read_during_merge(cfg.scheduler.read_during_merge);
        Self { cfg, exec: Executor::new(), euid: effective_uid(), no_tui }
    }
}

/// Global `--dry-run`: resolve and preview, print the plan, change nothing, exit 0.
pub static DRY_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn dry_run() -> bool {
    DRY_RUN.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn dispatch(cli: Cli, ctx: &mut Ctx) -> Result<i32> {
    DRY_RUN.store(cli.dry_run, std::sync::atomic::Ordering::SeqCst);
    crate::jsonout::JSON.store(cli.json, std::sync::atomic::Ordering::SeqCst);
    let mut p = StdioPrompter;
    match cli.command {
        #[cfg(feature = "tui")]
        None if crate::entry::frontend() == Frontend::Tui => run_dashboard(ctx),
        None => run_text_menu(ctx),
        Some(Command::Update(a)) => cmd_update(ctx, &a),
        Some(Command::Emerge(a)) => cmd_install_opts(
            ctx,
            &a.packages,
            &install::InstallOptions { pretend: a.pretend, binpkg: a.bin.resolve(ctx.cfg.binpkg.mode), reinstall: a.reinstall, autounmask: !a.no_autounmask, fast: a.fast.then(update::Jobs::here) },
            &mut p,
        ),
        Some(Command::Remove(a)) => cmd_remove(ctx, &a, &mut p),
        Some(Command::Search(a)) => cmd_search(ctx, &a),
        Some(Command::Info(a)) => cmd_info(ctx, &a, &mut p),
        Some(Command::History(a)) => cmd_history(ctx, &a),
        Some(Command::Check(a)) => cmd_check(ctx, a.full),
        Some(Command::Clean(a)) => cmd_clean(ctx, &a),
        Some(Command::Sync(a)) if a.to_git => cmd_to_git(ctx, &mut p, true),
        Some(Command::Sync(a)) if a.to_rsync => cmd_to_rsync(ctx, &mut p),
        Some(Command::Sync(a)) if a.fast => cmd_sync_fast(ctx, &mut p),
        Some(Command::Sync(_)) => cmd_sync(ctx),
        Some(Command::RawEmerge { args }) => cmd_raw_emerge(ctx, &args),
        Some(Command::Belongs { path }) => cmd_belongs(ctx, &path),
        Some(Command::Autounmask(a)) => cmd_autounmask(ctx, &a, &mut p),
        Some(Command::Rebuild(a)) => cmd_rebuild_opts(ctx, &a.package, a.overrides()?, a.trust_global, &mut p),
        Some(Command::Verify(a)) => cmd_verify(ctx, &a),
        Some(Command::Binpkg { action }) => cmd_binpkg(ctx, &action),
        Some(Command::Config { action: None }) => cmd_config(ctx, cli.config.as_deref()),
        Some(Command::Config { action: Some(crate::cli::ConfigAction::Schema) }) => {
            crate::jsonout::emit(&crate::extras::config_schema());
            Ok(0)
        }
        Some(Command::Config { action: Some(crate::cli::ConfigAction::Check { file }) }) => crate::extras::cmd_config_check(file.as_deref().or(cli.config.as_deref())),
        Some(Command::Stats) => crate::extras::cmd_stats(ctx),
        Some(Command::Doctor { report: false, .. }) => crate::extras::cmd_doctor(ctx),
        Some(Command::Doctor { report: true, log }) => crate::extras::cmd_doctor_report(ctx, log.as_deref()),
        Some(Command::Edit { file }) => crate::extras::cmd_edit(ctx, &file),
        Some(Command::Security { update }) => crate::extras::cmd_security(ctx, update),
        Some(Command::Moo) => crate::extras::cmd_moo(),
        Some(Command::Tip) => crate::extras::cmd_tip(),
        Some(Command::Completions { shell }) => {
            print!("{}", crate::completion::script(shell, crate::entry::command(), crate::entry::bin_name()));
            Ok(0)
        }
        Some(Command::Index { status }) => cmd_index(ctx, status),
        Some(Command::Rollback { package }) => crate::maint::cmd_rollback(ctx, &package, &mut p),
        Some(Command::Packages { installed, prefix }) => {
            for n in crate::completion::package_names(&ctx.cfg, installed, &prefix) {
                println!("{n}");
            }
            Ok(0)
        }
        Some(Command::Man) => {
            clap_mangen::Man::new(crate::entry::command()).render(&mut std::io::stdout())?;
            Ok(0)
        }
        Some(Command::Queue(a)) => {
            let mut items = Vec::new();
            for id in a.items.split(',') {
                items.push(ui::menu::MenuItem::from_id(id.trim()).ok_or_else(|| PortError::Selection(format!("unknown action '{id}'")))?);
            }
            if items.contains(&ui::menu::MenuItem::Exit) {
                return Err(PortError::Selection("exit cannot be queued".into()).into());
            }
            if items.iter().any(|i| i.needs_root()) {
                crate::runner::permissions::require_root(ctx.euid, "queue", &format!("queue {}", a.items))?;
            }
            run_items(ctx, &items, &mut p, a.binpkg);
            Ok(0)
        }
        Some(Command::World) => cmd_world(ctx),
        Some(Command::Tune(a)) => cmd_tune(ctx, &a),
        Some(Command::Why { atom }) => cmd_why(ctx, &atom),
        Some(Command::News { action: None }) => cmd_news(ctx),
        Some(Command::News { action: Some(crate::cli::NewsAction::Read) }) => cmd_news_read(ctx),
        Some(Command::Updates) => cmd_updates(ctx),
        Some(Command::Orphans) => cmd_orphans(ctx),
        Some(Command::Etc) => crate::extras::cmd_etc(ctx, &mut p),
        Some(Command::Size { top }) => cmd_size(ctx, top),
        Some(Command::Debug { action: crate::cli::DebugAction::Vdb { package } }) => cmd_debug_vdb(ctx, &package),
        Some(Command::Resume { skipfirst, list }) => crate::maint::cmd_resume(ctx, skipfirst, list, &mut p),
        Some(Command::Fetch { schedule: true, .. }) => {
            print!("{}", crate::maint::fetch_schedule(&crate::maint::port_path()));
            Ok(0)
        }
        Some(Command::Fetch { packages, world, build, .. }) => crate::maint::cmd_fetch(ctx, &packages, world, build, &mut p),
        Some(Command::Overlay { action }) => match action {
            crate::cli::OverlayAction::List { available, query } => crate::maint::cmd_overlay_list(ctx, available, query.as_deref()),
            crate::cli::OverlayAction::Enable { names } => crate::maint::cmd_overlay_enable(ctx, &names, &mut p),
            crate::cli::OverlayAction::Disable { names, remove } => crate::maint::cmd_overlay_disable(ctx, &names, remove, &mut p),
        },
        Some(Command::Use { package, changes, force }) => crate::maint::cmd_use(ctx, &package, &changes, force, &mut p),
        Some(Command::Cpuflags) => crate::maint::cmd_cpuflags(ctx),
        Some(Command::Patch { action }) => match action {
            crate::cli::PatchAction::Add { package, file, this_version } => crate::patches::cmd_patch_add(ctx, &package, &file, this_version, &mut p),
            crate::cli::PatchAction::List => crate::patches::cmd_patch_list(ctx),
            crate::cli::PatchAction::Remove { target } => crate::patches::cmd_patch_remove(ctx, &target, &mut p),
        },
        Some(Command::Variant(v)) => match v.action {
            Some(crate::cli::VariantAction::List) => crate::variants::cmd_list(ctx),
            Some(crate::cli::VariantAction::Pick { package, name }) => crate::variants::cmd_pick(ctx, &package, &name, &mut p),
            Some(crate::cli::VariantAction::Drop { package, name }) => crate::variants::cmd_drop(ctx, &package, name.as_deref(), &mut p),
            Some(crate::cli::VariantAction::Bench { package, bench_cmd, runs }) => {
                crate::variants::cmd_bench(ctx, &package, &crate::variants::After { no_bench: false, bench_cmd, runs }, &mut p)
            }
            None => {
                let pkg = v.package.ok_or_else(|| PortError::Selection("give a package: port variant <pkg> (add --a/--b to skip the chooser)".into()))?;
                let after = crate::variants::After { no_bench: v.no_bench, bench_cmd: v.bench_cmd, runs: v.runs };
                let any = v.a.is_some() || v.b.is_some() || v.a_use.is_some() || v.b_use.is_some();
                let given = if any {
                    if v.a_name == v.b_name {
                        return Err(PortError::Selection("the two variants need different names".into()).into());
                    }
                    Some(vec![
                        crate::variants::Spec::from_flags(&v.a_name, v.a.as_deref().unwrap_or(""), v.a_use.as_deref().unwrap_or(""))?,
                        crate::variants::Spec::from_flags(&v.b_name, v.b.as_deref().unwrap_or(""), v.b_use.as_deref().unwrap_or(""))?,
                    ])
                } else {
                    None
                };
                crate::variants::cmd_variant(ctx, &pkg, given, &after, &mut p)
            }
        },
    }
}
