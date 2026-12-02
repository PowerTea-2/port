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

pub struct RealRunner<'a> {
    ctx: &'a Ctx,
    prompter: StdioPrompter,
    log: Option<SessionLog>,
    #[cfg(feature = "tui")]
    theme: Theme,
    mode: UiMode,
    pub last_lines: Vec<String>,
    /// Output of the first step (or precheck) that failed: what diagnosis and autounmask read.
    pub failed_lines: Option<Vec<String>>,
    /// Summaries of `RunMode::Summarized` steps, repeated after the run: a later full-screen step
    /// (the compact install screen) would otherwise hide them.
    pub step_notes: Vec<(String, Vec<String>)>,
}

impl<'a> RealRunner<'a> {
    pub fn new(ctx: &'a Ctx, label: &str) -> Self {
        let log = if ctx.cfg.output.save_session_logs {
            SessionLog::create(&default_session_dir(), label, ctx.cfg.output.timestamps).ok()
        } else {
            None
        };
        Self {
            ctx,
            prompter: StdioPrompter,
            log,
            #[cfg(feature = "tui")]
            theme: load_theme(ctx),
            // `port` is plain output only; the compact install screen belongs to `portui`.
            mode: if crate::entry::frontend() == Frontend::Tui { ui::detect_ui_mode(ctx.no_tui, ctx.cfg.ui.compact_install) } else { UiMode::Plain },
            last_lines: Vec::new(),
            failed_lines: None,
            step_notes: Vec::new(),
        }
    }
    pub fn log_path(&self) -> Option<String> {
        self.log.as_ref().map(|l| l.path().display().to_string())
    }
}

fn outcome_from(code: i32, declined: bool) -> StepOutcome {
    if code == 0 {
        StepOutcome::Success
    } else if declined {
        StepOutcome::Declined
    } else {
        StepOutcome::Failed(code)
    }
}

impl StepRunner for RealRunner<'_> {
    fn run_step(&mut self, step: &CommandStep) -> StepOutcome {
        if let Some(l) = self.log.as_mut() {
            l.note(&format!("step '{}': {} {}", step.name, step.program, step.arguments.join(" ")));
        }
        self.last_lines.clear();
        // Waits while another writer (sync, merge) runs in this process; queries run alongside.
        let class = crate::scheduler::classify(&step.program, &step.arguments);
        let _slot = crate::scheduler::acquire(class);
        let backups = self.backup_world_if_depclean(step);
        let tuning = self.start_tuning(step);
        let outcome = self.run_step_inner(step);
        if let Some(t) = tuning {
            self.finish_tuning(t, &outcome);
        }
        if matches!(outcome, StepOutcome::Failed(_)) && self.failed_lines.is_none() {
            self.failed_lines = Some(self.last_lines.clone());
        }
        if let Some(b) = backups {
            let missing: Vec<_> = b.iter().filter(|p| !p.exists()).collect();
            if !missing.is_empty() {
                eprintln!("port: WARNING: world backup vanished during depclean: {missing:?}");
            }
        }
        outcome
    }

    fn capture(&mut self, program: &str, args: &[String]) -> Result<(i32, String), String> {
        // PTY so Portage prints exactly what it would on a terminal; read-only commands only.
        let _slot = crate::scheduler::acquire(crate::scheduler::classify(program, args));
        let r = run_headless(&self.ctx.exec, program, args, &[], None).map_err(|e| e.to_string())?;
        if r.code != 0 && self.failed_lines.is_none() {
            self.failed_lines = Some(r.lines.clone());
        }
        Ok((r.code, r.lines.join("\n")))
    }

    fn confirm(&mut self, prompt: &str) -> bool {
        matches!(
            self.prompter.ask(&format!("{prompt} [y/N] ")),
            Ok(Some(a)) if matches!(a.to_lowercase().as_str(), "y" | "yes")
        )
    }

    fn show(&mut self, text: &str) {
        println!("{text}");
    }
    fn tool_available(&self, program: &str) -> bool {
        self.ctx.exec.which(program).is_some()
    }
    fn is_root(&self) -> bool {
        self.ctx.euid == 0
    }
}

impl RealRunner<'_> {
    /// Before a real (non-pretend) depclean: copy world (and world_sets) and say how to restore.
    fn backup_world_if_depclean(&mut self, step: &CommandStep) -> Option<Vec<std::path::PathBuf>> {
        let is_depclean = step.program == "emerge" && step.arguments.iter().any(|a| a == "--depclean" || a == "-c") && !step.arguments.iter().any(|a| a == "--pretend" || a == "-p");
        if !is_depclean {
            return None;
        }
        let ts = crate::runner::logging::now_secs_pub();
        match crate::workflow::clean_report::backup_world(&self.ctx.cfg.paths.world_file, ts) {
            Ok(b) => {
                for f in &b {
                    println!("World backup: {}", f.display());
                }
                if let Some(first) = b.first() {
                    println!("Restore with:  cp {} {}", first.display(), self.ctx.cfg.paths.world_file.display());
                }
                Some(b)
            }
            Err(e) => {
                eprintln!("port: could not back up the world file ({e}); continuing is your decision at Portage's own prompt");
                None
            }
        }
    }

    /// Opt-in (`[tuning] collect`): sample while a merging emerge launched by port runs.
    fn start_tuning(&self, step: &CommandStep) -> Option<(crate::tune::Sampler, u64, u64)> {
        let merges = step.program == "emerge"
            && !step.arguments.iter().any(|a| matches!(a.as_str(), "--pretend" | "-p" | "--depclean" | "-c" | "--unmerge" | "-C" | "--info" | "--version" | "--sync"));
        (self.ctx.cfg.tuning.collect && merges).then(|| {
            let offset = std::fs::metadata(&self.ctx.cfg.paths.emerge_log).map_or(0, |m| m.len());
            (crate::tune::Sampler::start("/proc".into()), crate::runner::logging::now_secs_pub(), offset)
        })
    }

    fn finish_tuning(&self, (sampler, start, log_offset): (crate::tune::Sampler, u64, u64), outcome: &StepOutcome) {
        let (peaks, mut notes) = sampler.stop(); // the sampler ends as soon as emerge has exited
        let end = crate::runner::logging::now_secs_pub();
        let (proc, _) = crate::tune::read_proc(std::path::Path::new("/proc"));
        let env = crate::backend::portageq::envvars(&self.ctx.exec, &["MAKEOPTS", "EMERGE_DEFAULT_OPTS", "PORTAGE_NICENESS"]);
        let env = match env {
            Ok(m) => m,
            Err(e) => {
                notes.push(format!("active settings unavailable: {e}"));
                Default::default()
            }
        };
        let (jobs, load) = crate::tune::parse_jobs(env.get("EMERGE_DEFAULT_OPTS").map(String::as_str).unwrap_or(""));
        // only what this run appended (the log can be tens of megabytes)
        let log_tail = crate::backend::emergelog::read_since(&self.ctx.cfg.paths.emerge_log, log_offset).map(|(t, _)| t).unwrap_or_default();
        let rec = crate::tune::RunRecord {
            ts: start,
            exit: match outcome { StepOutcome::Success => 0, StepOutcome::Failed(c) => *c, _ => 1 },
            secs: end.saturating_sub(start),
            makeopts: env.get("MAKEOPTS").cloned().unwrap_or_default(),
            jobs,
            load_limit: load,
            niceness: env.get("PORTAGE_NICENESS").and_then(|n| n.parse().ok()),
            cpus: crate::tune::cpu_count(),
            ram_kb: proc.mem_total_kb.unwrap_or(0),
            swap_kb: proc.swap_total_kb.unwrap_or(0),
            peaks,
            packages: crate::tune::packages_from_emerge_log(&log_tail, start, end),
            oom_hint: crate::tune::looks_like_oom(&self.last_lines),
            notes,
        };
        if let Err(e) = crate::tune::append_run(&tuning_path(self.ctx), &rec) {
            eprintln!("warning: could not record tuning data: {e}");
        }
    }

    fn run_step_inner(&mut self, step: &CommandStep) -> StepOutcome {
        let compact = step.mode == RunMode::Progress && self.mode == UiMode::Compact;
        if let (false, Some(n)) = (compact, &step.note) {
            println!("{n}");
        }
        if step.mode == RunMode::Summarized && !self.ctx.no_tui {
            println!("{}... (full output in the session log)", step.name);
            return match run_headless(&self.ctx.exec, &step.program, &step.arguments, &step.env, self.log.as_mut()) {
                Ok(r) => {
                    let summary = summarize_step(&step.program, &r.lines);
                    for l in &summary {
                        println!("  {l}");
                    }
                    if !summary.is_empty() {
                        self.step_notes.push((step.name.clone(), summary.clone()));
                    }
                    if r.code != 0 {
                        for l in r.lines.iter().rev().take(20).collect::<Vec<_>>().into_iter().rev() {
                            println!("  | {l}");
                        }
                    }
                    let o = outcome_from(r.code, r.declined);
                    self.last_lines = r.lines;
                    o
                }
                Err(e) => {
                    eprintln!("port: {e:#}");
                    StepOutcome::Failed(127)
                }
            };
        }
        #[cfg(feature = "tui")]
        if compact {
            match installation::run_progress(&self.ctx.exec, step, &self.ctx.cfg, &self.theme, self.log.as_mut()) {
                Ok(r) => {
                    println!("{}", r.summary);
                    self.last_lines = r.lines;
                    return r.outcome;
                }
                Err(e) if format!("{e:#}").contains("tui-init") => {
                    eprintln!("port: compact interface unavailable ({e:#}); using plain output");
                }
                Err(e) => {
                    eprintln!("port: {e:#}");
                    return StepOutcome::Failed(1);
                }
            }
        }
        match run_relay(&self.ctx.exec, &step.program, &step.arguments, &step.env, self.log.as_mut()) {
            Ok(r) => {
                let o = outcome_from(r.code, r.declined);
                self.last_lines = r.lines;
                o
            }
            Err(e) => {
                eprintln!("port: {e:#}");
                StepOutcome::Failed(127)
            }
        }
    }

}

fn update_tools(ctx: &Ctx) -> update::Tools {
    update::Tools {
        emaint: ctx.exec.which("emaint").is_some(),
        eix_by_sync_hook: ctx.exec.which("eix-update").is_some() && crate::backend::eix::sync_hook_runs_eix(&ctx.cfg.paths.etc_dir.join("portage")),
    }
}

/// Short, plain-language summary of a `RunMode::Summarized` step's output.
fn summarize_step(program: &str, lines: &[String]) -> Vec<String> {
    match program {
        "eix-update" => crate::backend::eix::summarize_update(lines),
        "emaint" | "emerge" => {
            let mut v = crate::backend::emaint::summarize_sync(lines);
            if lines.iter().any(|l| l.contains("Database contains")) {
                v.extend(crate::backend::eix::summarize_update(lines));
            }
            v
        }
        _ => Vec::new(),
    }
}

pub fn run_workflow(ctx: &Ctx, wf: &Workflow) -> Result<i32> {
    Ok(run_workflow_ex(ctx, wf)?.code)
}

pub struct WfResult {
    pub code: i32,
    /// Output of the last step (for reactive autounmask).
    pub lines: Vec<String>,
    pub log: Option<String>,
    pub report: workflow::WorkflowReport,
}

pub fn run_workflow_ex(ctx: &Ctx, wf: &Workflow) -> Result<WfResult> {
    if dry_run() {
        println!("Dry run: {} (nothing will be executed)", wf.name);
        for (i, st) in wf.steps.iter().enumerate() {
            println!("  {}. {}{}", i + 1, st.name, if st.requires_root { " [root]" } else { "" });
            if let Some(pc) = &st.precheck {
                println!("       preview: {} {}", pc.program, pc.arguments.join(" "));
            }
            println!("       run:     {} {}", st.program, st.arguments.join(" "));
        }
        return Ok(WfResult { code: 0, lines: Vec::new(), log: None, report: workflow::WorkflowReport { workflow: wf.name.clone(), steps: Vec::new() } });
    }
    // A single `emerge --pretend` step: reuse the stored result when nothing it depends on changed.
    let pretend = match wf.steps.as_slice() {
        [st] if st.precheck.is_none() && workflow::pretend_cache::cacheable(&st.program, &st.arguments) => {
            let env = |v: &str| st.env.iter().find(|(k, _)| k == v).map(|(_, x)| x.clone()).or_else(|| std::env::var(v).ok());
            Some((st.name.clone(), workflow::pretend_cache::key(&ctx.cfg, &st.arguments, &env)))
        }
        _ => None,
    };
    let state_dir = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    if let Some((name, key)) = &pretend {
        if let Some(stored) = workflow::pretend_cache::load(&state_dir, key) {
            for l in &stored.lines {
                println!("{l}");
            }
            println!(
                "\n(Nothing Portage depends on has changed since {}: this is the saved result of the same emerge --pretend, not recalculated.)",
                crate::preflight::local_hm(stored.at)
            );
            let status = if stored.code == 0 { workflow::StepStatus::Succeeded } else { workflow::StepStatus::Failed(stored.code) };
            let report = workflow::WorkflowReport { workflow: wf.name.clone(), steps: vec![workflow::StepReport { name: name.clone(), status }] };
            return Ok(WfResult { code: stored.code, lines: stored.lines, log: None, report });
        }
    }
    let started = std::time::Instant::now();
    let log_offset = std::fs::metadata(&ctx.cfg.paths.emerge_log).map(|m| m.len()).unwrap_or(0);
    let mut runner = RealRunner::new(ctx, &wf.name);
    let report = workflow::execute(wf, &mut runner)?;
    after_run(ctx, wf, report.exit_code() == 0, started.elapsed().as_secs(), log_offset);
    if wf.steps.len() > 1 || !report.complete() {
        println!("\n{}", report.summary());
    }
    if wf.steps.iter().any(|s| s.mode == RunMode::Progress) {
        for (name, lines) in &runner.step_notes {
            println!("{name}:");
            for l in lines {
                println!("  {l}");
            }
        }
    }
    let log = runner.log_path();
    if let Some(p) = &log {
        println!("Session log: {p}");
    }
    let lines = runner.failed_lines.take().unwrap_or_else(|| std::mem::take(&mut runner.last_lines));
    if let Some((_, key)) = &pretend {
        let code = report.exit_code();
        if code != crate::exitcode::CANCELLED && !lines.is_empty() {
            workflow::pretend_cache::store(&state_dir, key, &workflow::pretend_cache::Stored { code, at: crate::runner::logging::now_secs_pub(), lines: lines.clone() });
        }
    }
    Ok(WfResult { code: report.exit_code(), lines, log, report })
}

pub(crate) fn yes(p: &mut dyn Prompter, q: &str) -> Result<bool> {
    Ok(p.ask(q)?.map_or(false, |a| matches!(a.trim().to_lowercase().as_str(), "y" | "yes")))
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Journal of every line port writes under /etc/portage.
pub fn change_journal(ctx: &Ctx) -> std::path::PathBuf {
    config_journal::path_in(&ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consent {
    /// Written in a marked block and journaled under these numbers.
    Applied { ids: Vec<u64>, mode: Mode },
    /// Nothing written: retry with `ACCEPT_KEYWORDS` in emerge's environment (whole transaction).
    OneShot(String),
    Declined,
    /// Portage asked for nothing that is not already configured.
    Nothing,
}

/// Journals entries just written and tells the user (with the undo command).
pub(crate) fn record_added(ctx: &Ctx, written: &[(std::path::PathBuf, String)], mode: Mode, p: &mut dyn Prompter) -> Vec<u64> {
    let path = change_journal(ctx);
    let pd = portage_dir(ctx);
    let first = config_journal::next_id(&path);
    let ts = now_secs();
    let events: Vec<config_journal::Event> = written
        .iter()
        .enumerate()
        .map(|(i, (file, entry))| config_journal::Event {
            ts,
            id: first + i as u64,
            event: "added".into(),
            file: file.display().to_string(),
            entry: entry.clone(),
            kind: autounmask::Kind::of_path(&pd, file).map(|k| k.name().to_string()).unwrap_or_default(),
            cp: autounmask::parse_atom(entry.split_whitespace().next().unwrap_or("")).map(|a| a.cp).unwrap_or_default(),
            mode: Some(mode),
            ..Default::default()
        })
        .collect();
    if let Err(e) = config_journal::append(&path, &events) {
        eprintln!("port: WARNING: could not journal the change ({e}); `port autounmask list` still shows the block");
    }
    let ids: Vec<u64> = events.iter().map(|e| e.id).collect();
    for e in &events {
        p.say(&format!("  + #{} {} ({}) in {}", e.id, e.entry, mode.name(), e.file));
    }
    if let (Some(f), Some(l)) = (ids.first(), ids.last()) {
        let r = if f == l { f.to_string() } else { (*f..=*l).map(|i| i.to_string()).collect::<Vec<_>>().join(" ") };
        p.say(&format!("  undo:  sudo port autounmask revert {r}"));
    }
    ids
}

/// Records the build result for journal entry `id`.
pub fn journal_result(ctx: &Ctx, id: u64, code: i32) {
    journal_event(ctx, id, "result", |e| e.result = if code == 0 { "success".into() } else { "failed".into() });
}

/// Marks journal entry `id` as removed.
pub fn journal_removed_id(ctx: &Ctx, id: u64, reason: &str) {
    journal_event(ctx, id, "removed", |e| e.reason = reason.into());
}

fn journal_event(ctx: &Ctx, id: u64, event: &str, f: impl FnOnce(&mut config_journal::Event)) {
    let mut e = config_journal::Event { ts: now_secs(), id, event: event.into(), ..Default::default() };
    f(&mut e);
    if let Err(err) = config_journal::append(&change_journal(ctx), &[e]) {
        eprintln!("port: WARNING: could not journal: {err}");
    }
}

/// Shows the config changes Portage asked for (with warnings for risky ones) and applies them
/// after confirmation, or directly for routine changes when `[autounmask] auto_apply` is on.
/// With `during_run`, temporary mode and (keyword-only) one-shot `ACCEPT_KEYWORDS` are offered too.
pub fn offer_changes(ctx: &Ctx, changes: &[autounmask::Change], p: &mut dyn Prompter, during_run: bool) -> Result<Consent> {
    let plans = autounmask::plan_scoped(&portage_dir(ctx), changes, ctx.cfg.autounmask.keywords);
    if plans.is_empty() {
        return Ok(Consent::Nothing);
    }
    let auto = ctx.cfg.autounmask.auto_apply && autounmask::is_routine(changes);
    p.say(if auto {
        "\nPortage needs these configuration changes; applying them ([autounmask] auto_apply):\n"
    } else {
        "\nPortage needs these configuration changes to proceed (nothing has been written yet):\n"
    });
    p.say(&autounmask::render(&plans));
    p.say("They are added inside a marked block and journaled; undo any time with:  sudo port autounmask revert");
    if dry_run() {
        p.say("Dry run: nothing was written.");
        return Ok(Consent::Declined);
    }
    let mut mode = Mode::Persistent;
    if !auto {
        let one_shot = autounmask::one_shot_keywords(changes);
        let answer = if during_run {
            p.say("\n  y  apply (persistent: stays until you revert it)");
            p.say("  t  apply temporarily (removed again after this run)");
            if let Some(k) = &one_shot {
                p.say(&format!("  o  one-shot: ACCEPT_KEYWORDS=\"{k}\" for this run only, nothing written\n     (applies to the WHOLE transaction, not just these packages)"));
            }
            p.say("  n  change nothing");
            p.ask(if one_shot.is_some() { "Choice [y/t/o/N]: " } else { "Choice [y/t/N]: " })?.unwrap_or_default().trim().to_lowercase()
        } else {
            p.ask("Apply these changes? [y/N] ")?.unwrap_or_default().trim().to_lowercase()
        };
        match answer.as_str() {
            "y" | "yes" => {}
            "t" if during_run => mode = Mode::Temporary,
            "o" if during_run => {
                if let Some(k) = one_shot {
                    return Ok(Consent::OneShot(k));
                }
                return Ok(Consent::Declined);
            }
            _ => return Ok(Consent::Declined),
        }
    }
    let written = autounmask::apply(&plans, now_secs()).map_err(|e| anyhow::anyhow!("writing configuration: {e}"))?;
    let ids = record_added(ctx, &written, mode, p);
    Ok(Consent::Applied { ids, mode })
}

/// After a run: records the build result for entries added during it, then removes temporary
/// ones. When the package is installed, removing its entry makes the next @world update try to
/// downgrade it or report a conflict, so that needs a confirmation (declining keeps it).
fn finish_entries(ctx: &Ctx, added: &[(u64, Mode)], code: i32, p: &mut dyn Prompter) -> Result<()> {
    if added.is_empty() {
        return Ok(());
    }
    let result = match code {
        0 => "success",
        c if c == crate::exitcode::CANCELLED => "cancelled",
        _ => "failed",
    };
    for (id, _) in added {
        journal_event(ctx, *id, "result", |e| e.result = result.into());
    }
    let pd = portage_dir(ctx);
    let entries = config_journal::load(&change_journal(ctx));
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    for (id, mode) in added {
        if *mode != Mode::Temporary {
            continue;
        }
        let Some(e) = entries.iter().find(|e| e.id == *id) else { continue };
        let have = if e.cp.is_empty() { Vec::new() } else { vdb::versions_of(&installed, &e.cp) };
        if !have.is_empty() && matches!(e.kind.as_str(), "keyword" | "mask") {
            p.say(&format!(
                "\nTemporary entry #{} ({}): {} is installed ({}). Removing it makes the next @world update try to downgrade {} or report a conflict.",
                e.id, e.entry, e.cp, have.join(", "), e.cp
            ));
            if !yes(p, "Remove it anyway? [y/N] ")? {
                journal_event(ctx, e.id, "mode", |x| x.mode = Some(Mode::Persistent));
                p.say(&format!("  kept #{} as persistent (remove later with: sudo port autounmask revert {})", e.id, e.id));
                continue;
            }
        }
        let (file, entry) = (e.file.clone(), e.entry.clone());
        autounmask::remove_entries(&pd, &|f, l| f == file && l == entry, true)?;
        journal_event(ctx, e.id, "removed", |x| x.reason = "temporary".into());
        p.say(&format!("  - removed temporary entry #{} {}", e.id, e.entry));
    }
    Ok(())
}

/// The exact command a retry would run (environment overrides first).
fn command_line(step: &CommandStep) -> String {
    let env: Vec<String> = step.env.iter().map(|(k, v)| format!("{k}={}", shell_words::quote(v))).collect();
    let args: Vec<String> = step.arguments.iter().map(|a| shell_words::quote(a).into_owned()).collect();
    format!("{}{} {}", if env.is_empty() { String::new() } else { format!("{} ", env.join(" ")) }, step.program, args.join(" "))
}

/// Runs a workflow and, when it fails, reads the output of the run that already failed (no
/// extra dependency calculation):
/// - config changes Portage asks for (keyword/USE/licence/mask) are shown and applied after
///   confirmation (persistent, temporary, or one-shot ACCEPT_KEYWORDS); the run resumes at the
///   failed step;
/// - otherwise the failure is explained, and retries are offered one keypress each, always
///   showing the exact command first: resolution (--backtrack, --complete-graph,
///   --verbose-conflicts, --exclude) and build recovery (MAKEOPTS=-j1, -O2 without LTO).
pub fn run_with_autounmask(ctx: &Ctx, build: &dyn Fn() -> Workflow, enabled: bool, p: &mut dyn Prompter) -> Result<WfResult> {
    let mut resume: Option<String> = None;
    let mut extra_args: Vec<(String, String)> = Vec::new();
    let mut extra_env: Vec<(String, String, String)> = Vec::new();
    let mut tried: Vec<workflow::diagnose::Retry> = Vec::new();
    let mut added: Vec<(u64, Mode)> = Vec::new();
    let mut rounds = 0;
    let assemble = |resume: &Option<String>, args: &[(String, String)], env: &[(String, String, String)]| {
        let mut wf = build();
        if let Some(s) = resume {
            wf = wf.resume_from(s);
        }
        for (step, arg) in args {
            wf = wf.with_arg(step, arg);
        }
        for (step, k, v) in env {
            wf = wf.with_env(step, k, v);
        }
        wf
    };
    let r = loop {
        let wf = assemble(&resume, &extra_args, &extra_env);
        let r = run_workflow_ex(ctx, &wf)?;
        if r.code == 0 || dry_run() || rounds >= 6 {
            break r;
        }
        let Some(failed) = r.report.first_failed().map(String::from) else { break r };
        if enabled && ctx.cfg.behavior.autounmask {
            match offer_changes(ctx, &autounmask::parse(&r.lines), p, true)? {
                Consent::Applied { ids, mode } => {
                    added.extend(ids.into_iter().map(|i| (i, mode)));
                    println!("Retrying '{failed}'...\n");
                    resume = Some(failed);
                    rounds += 1;
                    continue;
                }
                Consent::OneShot(k) => {
                    println!("Retrying '{failed}' with ACCEPT_KEYWORDS=\"{k}\" (this run only)...\n");
                    extra_env.push((failed.clone(), "ACCEPT_KEYWORDS".into(), k));
                    resume = Some(failed);
                    rounds += 1;
                    continue;
                }
                Consent::Declined => {
                    println!("Nothing was changed.");
                    break r;
                }
                Consent::Nothing => {}
            }
        }
        if !ctx.cfg.install.explain_failures {
            break r;
        }
        let step = wf.steps.iter().find(|s| s.name == failed);
        let mut seen: Vec<String> = step.map(|s| s.arguments.clone()).unwrap_or_default();
        seen.extend(step.map(|s| s.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>()).unwrap_or_default());
        let lines = workflow::diagnose::with_build_log(&r.lines, 300);
        let ds = workflow::diagnose::analyze(&lines, &seen);
        if ds.is_empty() {
            break r;
        }
        p.say(&format!("\nWhat went wrong:{}", workflow::diagnose::render(&ds)));
        let options: Vec<workflow::diagnose::Retry> = ds.iter().flat_map(|d| d.retries.iter().cloned()).filter(|x| !tried.contains(x)).collect();
        if options.is_empty() {
            break r;
        }
        p.say("\nport can retry (nothing runs until you choose):");
        for (i, o) in options.iter().enumerate() {
            let mut a = extra_args.clone();
            a.extend(o.args().into_iter().map(|x| (failed.clone(), x)));
            let mut e = extra_env.clone();
            e.extend(o.env().into_iter().map(|(k, v)| (failed.clone(), k, v)));
            let preview = assemble(&Some(failed.clone()), &a, &e);
            p.say(&format!("  {}  {}", i + 1, o.label()));
            if let workflow::diagnose::Retry::SafeFlags(cp) = o {
                let (ch, _) = autounmask::safe_flags(cp);
                p.say(&format!("       writes: {} -> {}  and  env/{}", autounmask::target(&portage_dir(ctx), autounmask::Kind::Env).display(), ch.entry, autounmask::env_file_name(cp)));
            }
            if let Some(st) = preview.steps.iter().find(|s| s.name == failed) {
                p.say(&format!("       runs:   {}", command_line(st)));
            }
        }
        let pick = p.ask(&format!("Choose 1-{} (Enter to stop): ", options.len()))?.unwrap_or_default();
        let Some(choice) = pick.trim().parse::<usize>().ok().filter(|n| (1..=options.len()).contains(n)).map(|n| options[n - 1].clone()) else {
            break r;
        };
        if let workflow::diagnose::Retry::SafeFlags(cp) = &choice {
            let (ch, body) = autounmask::safe_flags(cp);
            let pd = portage_dir(ctx);
            autounmask::write_env_file(&pd, cp, &body).map_err(|e| anyhow::anyhow!("writing env file: {e}"))?;
            let plans = autounmask::plan(&pd, &[ch]);
            let written = autounmask::apply(&plans, now_secs()).map_err(|e| anyhow::anyhow!("writing package.env: {e}"))?;
            added.extend(record_added(ctx, &written, Mode::Persistent, p).into_iter().map(|i| (i, Mode::Persistent)));
        }
        extra_args.extend(choice.args().into_iter().map(|x| (failed.clone(), x)));
        extra_env.extend(choice.env().into_iter().map(|(k, v)| (failed.clone(), k, v)));
        tried.push(choice);
        resume = Some(failed);
        rounds += 1;
    };
    finish_entries(ctx, &added, r.code, p)?;
    Ok(r)
}

fn stale_warning(ctx: &Ctx) {
    if ctx.exec.which("eix").is_some() {
        let st = index_state(&ctx.cfg.paths.eix_cache, &ctx.cfg.paths.repos_dir);
        if let Some(h) = stale_hint(&st) {
            eprintln!("warning: {h}");
        }
    }
}

fn eix_ready(ctx: &Ctx) -> Result<(), PortError> {
    if !ctx.cfg.resolver.use_eix {
        return Err(PortError::Config(
            "resolver.use_eix is false; pass category-qualified atoms or enable it".into(),
        ));
    }
    require_tool(&ctx.exec, "eix", "Fuzzy package resolution requires it. Install it, or pass a category-qualified atom such as app-editors/neovim.")
}

pub(crate) fn resolve(ctx: &Ctx, queries: &[String], installed_only: bool, p: &mut dyn Prompter) -> Result<Vec<String>> {
    resolve_in(ctx, &vdb::scan(&ctx.cfg.paths.vdb), queries, installed_only, p)
}

/// `resolve` with a vdb scan the caller already has (one directory walk per command).
pub(crate) fn resolve_in(ctx: &Ctx, installed: &[vdb::InstalledPkg], queries: &[String], installed_only: bool, p: &mut dyn Prompter) -> Result<Vec<String>> {
    let opts = ResolverOptions::from_config(&ctx.cfg.resolver);
    if queries.iter().all(|q| is_atom(q)) {
        return Ok(resolve_all(&VdbSource { installed }, installed, queries, &opts, p)?);
    }
    if installed_only {
        return Ok(resolve_all(&VdbSource { installed }, installed, queries, &opts, p)?);
    }
    eix_ready(ctx)?;
    stale_warning(ctx);
    let src = EixSource { exec: &ctx.exec };
    Ok(resolve_all(&src, installed, queries, &opts, p)?)
}

pub fn cmd_update(ctx: &Ctx, a: &UpdateArgs) -> Result<i32> {
    let opts = update::UpdateOptions { pretend: a.pretend, no_clean: a.no_clean, with_bdeps: a.with_bdeps, binpkg: a.bin.resolve(ctx.cfg.binpkg.mode) };
    let tools = update_tools(ctx);
    let smart = !a.pretend && ctx.cfg.behavior.autounmask;
    let build = || {
        let wf = update::build(&ctx.cfg, &opts, &tools);
        if smart {
            autounmask::SUGGEST_ONLY.iter().fold(wf, |wf, arg| wf.with_arg(update::WORLD, arg))
        } else {
            wf
        }
    };
    let code = run_with_autounmask(ctx, &build, smart, &mut StdioPrompter)?.code;
    if code == 0 && !a.pretend && !dry_run() && ctx.cfg.preflight.enabled {
        for l in post_update_checklist(ctx) {
            println!("{l}");
        }
    }
    Ok(code)
}

/// After a successful update: what still needs the user (same read-only checks as preflight, run
/// once the transaction has exited), plus a kernel hint. Items that could not be checked are not claimed.
pub fn post_update_checklist(ctx: &Ctx) -> Vec<String> {
    use crate::preflight::{run_tasks, State, Task};
    let facts = run_tasks(
        &[Task::News, Task::PendingConfig, Task::PreservedLibs, Task::Glsa],
        &ctx.cfg,
        &ctx.exec,
        std::time::Duration::from_secs(ctx.cfg.preflight.timeout_secs),
    );
    let mut out: Vec<String> = facts.iter().filter(|f| f.state == State::Attention).map(|f| format!("  - {}: {}", f.task.name(), f.detail)).collect();
    let running = crate::workflow::clean_report::running_kernel();
    let newest = std::fs::read_dir(&ctx.cfg.paths.src_dir)
        .map(|rd| rd.flatten().filter_map(|e| e.file_name().to_string_lossy().strip_prefix("linux-").map(String::from)).max())
        .ok()
        .flatten();
    if let Some(n) = newest.filter(|n| !running.is_empty() && *n != running && n.as_str() > running.as_str()) {
        out.push(format!("  - Kernel: sources for {n} are installed but {running} is running: rebuild and reboot if you want the newer kernel"));
    }
    if out.is_empty() {
        return vec!["\nAfter the update: nothing needs attention (checks that could not run are not counted).".into()];
    }
    out.insert(0, "\nAfter the update, still to do:".into());
    out
}

pub fn cmd_install(ctx: &Ctx, packages: &[String], pretend: bool, no_autounmask: bool, binpkg: BinpkgMode, p: &mut dyn Prompter) -> Result<i32> {
    cmd_install_opts(ctx, packages, &install::InstallOptions { pretend, binpkg, reinstall: false, autounmask: !no_autounmask }, p)
}

pub fn cmd_install_opts(ctx: &Ctx, packages: &[String], o: &install::InstallOptions, p: &mut dyn Prompter) -> Result<i32> {
    let pretend = o.pretend;
    if !pretend {
        require_root(ctx.euid, "install", &format!("install {}", packages.join(" ")))?;
    }
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let atoms = match resolve_in(ctx, &installed, packages, false, p) {
        Ok(a) => a,
        Err(e) => match e.downcast_ref::<PortError>() {
            Some(PortError::Cancelled) => {
                println!("Cancelled; nothing was installed.");
                return Ok(crate::exitcode::CANCELLED);
            }
            _ => return Err(e),
        },
    };
    println!("Installing: {}", atoms.join(" "));
    if ctx.cfg.install.noreplace && !o.reinstall {
        let have: Vec<String> = atoms
            .iter()
            .filter(|a| !a.starts_with(|c: char| "=<>~@".contains(c)))
            .filter_map(|a| {
                let v = vdb::versions_of(&installed, a);
                (!v.is_empty()).then(|| format!("{a} ({})", v.join(", ")))
            })
            .collect();
        if !have.is_empty() {
            println!("Already installed (kept as is; added to @world if missing): {}", have.join(", "));
            println!("  To rebuild anyway:  sudo port install --reinstall {}", packages.join(" "));
        }
    }
    // Autounmask is reactive: it reads the output of the run that already failed,
    // so a normal install costs no extra dependency calculation.
    let opts = install::InstallOptions { autounmask: o.autounmask && !pretend && ctx.cfg.behavior.autounmask, ..*o };
    let wf = || install::build_with(&atoms, &ctx.cfg, &opts);
    Ok(run_with_autounmask(ctx, &wf, opts.autounmask, p)?.code)
}

pub fn cmd_remove(ctx: &Ctx, a: &RemoveArgs, p: &mut dyn Prompter) -> Result<i32> {
    require_root(ctx.euid, "remove", &format!("remove {}", a.packages.join(" ")))?;
    let atoms = match resolve(ctx, &a.packages, true, p) {
        Ok(x) => x,
        Err(e) => match e.downcast_ref::<PortError>() {
            Some(PortError::Cancelled) => {
                println!("Cancelled; nothing was removed.");
                return Ok(crate::exitcode::CANCELLED);
            }
            _ => return Err(e),
        },
    };
    run_workflow(ctx, &remove::build(&atoms, &ctx.cfg, a.deselect_only))
}

pub fn cmd_search(ctx: &Ctx, a: &SearchArgs) -> Result<i32> {
    eix_ready(ctx)?;
    stale_warning(ctx);
    // The vdb scan (thousands of small reads) overlaps with the eix processes.
    let vdb_path = ctx.cfg.paths.vdb.clone();
    let scan = std::thread::spawn(move || {
        let _slot = crate::scheduler::acquire(crate::scheduler::Class::ReadOnly);
        vdb::scan_names(&vdb_path) // only versions are shown
    });
    let src = EixSource { exec: &ctx.exec };
    let opts = ResolverOptions::from_config(&ctx.cfg.resolver);
    let ranked = if is_atom(&a.query) {
        let installed = scan.join().unwrap_or_default();
        let mut c = src.search(&a.query, SearchMode::Atom)?;
        crate::resolver::fill_installed(&mut c, &installed);
        c.into_iter()
            .map(|candidate| crate::resolver::matching::Ranked { candidate, kind: crate::resolver::matching::MatchKind::Exact, score: 100 })
            .collect()
    } else {
        let dist = if opts.fuzzy { opts.distance } else { 0 };
        let modes: Vec<SearchMode> = if dist > 0 { vec![SearchMode::Substring, SearchMode::Fuzzy(dist)] } else { vec![SearchMode::Substring] };
        let mut results = src.search_all(&a.query, &modes).into_iter();
        let mut cands = results.next().unwrap_or_else(|| Ok(Vec::new()))?;
        for r in results {
            crate::resolver::merge(&mut cands, r?);
        }
        let installed = scan.join().unwrap_or_default();
        crate::resolver::fill_installed(&mut cands, &installed);
        crate::resolver::matching::rank(&a.query, cands, dist as usize)
    };
    if ranked.is_empty() {
        println!("No packages match '{}'.", a.query);
        return Ok(1);
    }
    println!("{} result(s) for '{}'{}\n", ranked.len(), a.query, if ranked.len() > a.limit { format!(" (showing {})", a.limit) } else { String::new() });
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for r in ranked.iter().take(a.limit) {
        let c = &r.candidate;
        let ver = c.best_version().map(|v| v.id.clone()).unwrap_or_else(|| "-".into());
        writeln!(out, "  {} {:<34} {:<12} {}", if c.is_installed() { "✓" } else { " " }, c.atom(), ver, c.description)?;
    }
    out.flush()?;
    drop(out);
    println!("\n  ✓ = installed. Details: port info <category/package>");
    Ok(0)
}

pub fn cmd_info(ctx: &Ctx, a: &InfoArgs, p: &mut dyn Prompter) -> Result<i32> {
    crate::resolver::validate_query(&a.package)?;
    // versions are all this needs: no SLOT/repository read for every installed package
    let installed = vdb::scan_names(&ctx.cfg.paths.vdb);
    let atom = if is_atom(&a.package) {
        a.package.clone()
    } else {
        resolve(ctx, std::slice::from_ref(&a.package), false, p)?.remove(0)
    };
    let plain = atom.trim_start_matches(|c: char| "=<>~!".contains(c));
    let plain = plain.split(|c| c == ':' || c == '[').next().unwrap_or(plain);
    let (cat, name) = plain.split_once('/').unwrap_or(("", plain));
    let key = match vdb::split_pf(name) {
        Some((pn, _)) if atom.starts_with(|c: char| "=~<>".contains(c)) => format!("{cat}/{pn}"),
        _ => format!("{cat}/{name}"),
    };
    println!("{atom}");
    if ctx.exec.which("eix").is_some() {
        let src = EixSource { exec: &ctx.exec };
        if let Ok(mut found) = src.search(&key, SearchMode::Atom) {
            crate::resolver::fill_installed(&mut found, &installed);
            if let Some(c) = found.first() {
                if !c.description.is_empty() {
                    println!("  Description: {}", c.description);
                }
                if !c.homepage.is_empty() {
                    println!("  Homepage:    {}", c.homepage);
                }
                println!("  Status:      {}", c.status());
                println!("  Installed:   {}", if c.installed.is_empty() { "no".to_string() } else { c.installed.join(", ") });
                println!("  Available:");
                for v in &c.versions {
                    let state = if !v.keywords.is_empty() {
                        v.keywords.clone()
                    } else {
                        use crate::backend::eix::Visibility as V;
                        match v.visibility() {
                            V::Visible => "available".into(),
                            V::Testing => "~arch (testing)".into(),
                            V::NoKeyword => "** (no keywords)".into(),
                            V::Masked => format!("masked ({})", v.masks.join(", ")),
                        }
                    };
                    println!("    {:<14} {:<10} {state}", v.id, v.repository);
                }
            } else {
                println!("  (not found in the eix index; it may be installed from a removed repository)");
            }
        }
    } else {
        let iv = vdb::versions_of(&installed, &key);
        println!("  Installed: {}", if iv.is_empty() { "no".into() } else { iv.join(", ") });
        println!("  (install app-portage/eix for repository details)");
    }
    let mut wanted: Vec<(&str, &str)> = Vec::new();
    if a.deps { wanted.push(("Dependencies", "depgraph")); }
    if a.rdeps { wanted.push(("Reverse dependencies", "depends")); }
    if a.uses { wanted.push(("USE flags", "uses")); }
    if a.files { wanted.push(("Installed files", "files")); }
    if wanted.is_empty() {
        println!("\n  More: port info {} --deps --rdeps --uses --files", a.package);
        return Ok(0);
    }
    // Installed: everything comes from the vdb (no subprocess). Not installed: equery.
    let inst: Vec<(String, std::path::PathBuf)> = vdb::instances(&ctx.cfg.paths.vdb)
        .into_iter()
        .filter(|(cpv, _)| cpv.split_once('/').and_then(|(c, pf)| vdb::split_pf(pf).map(|(n, _)| format!("{c}/{n}"))).as_deref() == Some(key.as_str()))
        .collect();
    if !inst.is_empty() {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        for (title, sub) in &wanted {
            writeln!(out, "\n── {title} ──")?;
            for (cpv, dir) in &inst {
                if inst.len() > 1 {
                    writeln!(out, "{cpv}:")?;
                }
                match *sub {
                    "depgraph" => {
                        for (var, atoms) in vdb::deps_of(dir) {
                            writeln!(out, "  {var}:")?;
                            for a in atoms {
                                writeln!(out, "    {a}")?;
                            }
                        }
                    }
                    "depends" => {
                        for (r, via) in vdb::reverse_deps(&ctx.cfg.paths.vdb, &key) {
                            writeln!(out, "  {r}  ({})", via.join(", "))?;
                        }
                    }
                    "uses" => {
                        let on: Vec<String> = vdb::read_var(dir, "USE").unwrap_or_default().split_whitespace().map(String::from).collect();
                        for f in vdb::read_var(dir, "IUSE").unwrap_or_default().split_whitespace() {
                            let f = f.trim_start_matches(['+', '-']);
                            writeln!(out, "  {} {f}", if on.iter().any(|u| u == f) { "+" } else { "-" })?;
                        }
                    }
                    _ => {
                        for (kind, path) in vdb::contents(dir) {
                            if kind != "dir" {
                                writeln!(out, "  {path}")?;
                            }
                        }
                    }
                }
            }
        }
        out.flush()?;
        return Ok(0);
    }
    require_tool(&ctx.exec, "equery", "It provides dependency, USE and file information for packages that are not installed.")?;
    for (title, sub) in wanted {
        println!("\n── {title} ──");
        ctx.exec.run_inherit("equery", &[sub.to_string(), atom.clone()])?;
    }
    Ok(0)
}

pub fn cmd_history(ctx: &Ctx, a: &HistoryArgs) -> Result<i32> {
    if !a.native && ctx.exec.which("emlop").is_some() {
        let r = ctx.exec.capture("emlop", &["log".into()])?;
        if r.outcome.success() {
            let lines: Vec<&str> = r.stdout.lines().collect();
            for l in &lines[lines.len().saturating_sub(a.limit)..] {
                println!("{l}");
            }
            print_journal(ctx, a.limit);
            return Ok(0);
        }
        eprintln!("emlop failed; falling back to {}", ctx.cfg.paths.emerge_log.display());
    }
    match std::fs::read_to_string(&ctx.cfg.paths.emerge_log) {
        Ok(text) => print!("{}", history::render(&history::parse(&text), a.limit)),
        Err(e) => eprintln!("note: cannot read {}: {e}", ctx.cfg.paths.emerge_log.display()),
    }
    print_journal(ctx, a.limit);
    Ok(0)
}

pub fn cmd_check(ctx: &Ctx, full: bool) -> Result<i32> {
    let f = workflow::check::run(&ctx.cfg, &ctx.exec, ctx.euid, full);
    let code = workflow::check::exit_code(&f);
    if crate::jsonout::on() {
        crate::jsonout::emit(&crate::jsonout::findings(&f, code));
    } else {
        println!("{}", workflow::check::render(&f));
    }
    Ok(code)
}

pub fn cmd_clean(ctx: &Ctx, a: &CleanArgs) -> Result<i32> {
    if a.report {
        let cats = crate::workflow::clean_report::gather(&ctx.cfg, crate::workflow::clean_report::emerge_active(), &crate::workflow::clean_report::running_kernel());
        if crate::jsonout::on() {
            crate::jsonout::emit(&crate::jsonout::clean_report(&cats));
        } else {
            print!("{}", crate::workflow::clean_report::render(&cats));
        }
        return Ok(0);
    }
    if a.logs {
        return cmd_clean_logs(ctx, &mut StdioPrompter);
    }
    if a.deep && !a.distfiles && !a.binpkgs {
        return Err(PortError::Selection("--deep goes with --distfiles or --binpkgs".into()).into());
    }
    let wf = if a.distfiles {
        cleanup::distfiles_opts(&ctx.cfg, a.deep)
    } else if a.binpkgs {
        cleanup::binpkgs_opts(&ctx.cfg, a.deep)
    } else if a.preserved {
        cleanup::preserved_rebuild(&ctx.cfg)
    } else {
        cleanup::depclean(&ctx.cfg)
    };
    run_workflow(ctx, &wf)
}

/// Tier 1: lists the exact files, then deletes only those after confirmation.
pub fn cmd_clean_logs(ctx: &Ctx, p: &mut dyn Prompter) -> Result<i32> {
    use crate::workflow::clean_report as cr;
    require_root(ctx.euid, "clean --logs", "clean --logs")?;
    if cr::emerge_active() {
        return Err(PortError::Precondition("emerge is running; build logs are in use. Try again when it has finished".into()).into());
    }
    let files = cr::log_files(&ctx.cfg.paths.log_dir);
    if files.is_empty() {
        println!("No build logs or elogs to remove.");
        return Ok(0);
    }
    let mut total = 0;
    for f in &files {
        let b = cr::allocated_bytes(f);
        total += b;
        println!("  {:>10}  {}", cr::human(b), f.display());
    }
    println!("{} file(s), {} allocated. emerge.log is never touched.", files.len(), cr::human(total));
    if dry_run() {
        println!("Dry run: nothing was deleted.");
        return Ok(0);
    }
    let yes = p.ask("Delete exactly these files? [y/N] ")?.map_or(false, |a| matches!(a.to_lowercase().as_str(), "y" | "yes"));
    if !yes {
        println!("Cancelled; nothing was deleted.");
        return Ok(crate::exitcode::CANCELLED);
    }
    let (ok, errs) = cr::delete_listed(&files);
    for e in &errs {
        eprintln!("port: {e}");
    }
    println!("Deleted {ok} file(s).");
    Ok(if errs.is_empty() { 0 } else { 1 })
}

pub fn cmd_sync(ctx: &Ctx) -> Result<i32> {
    let mut cfg = ctx.cfg.clone();
    cfg.update.sync = true;
    let tools = update_tools(ctx);
    let mut wf = update::build(&cfg, &update::UpdateOptions::default(), &tools);
    wf.name = "Sync".into();
    wf.invocation = "sync".into();
    wf.steps.retain(|s| s.name == update::SYNC || s.name == update::EIX);
    run_workflow(ctx, &wf)
}

pub fn cmd_raw_emerge(ctx: &Ctx, args: &[String]) -> Result<i32> {
    cmd_raw_emerge_with(ctx, args, &mut StdioPrompter)
}

/// Passthrough with a safety look first: notes and warnings go to stderr; dangerous combinations
/// need a typed `yes` (and are refused when there is no one to answer).
pub fn cmd_raw_emerge_with(ctx: &Ctx, args: &[String], p: &mut dyn Prompter) -> Result<i32> {
    require_tool(&ctx.exec, "emerge", "Portage is required.")?;
    let a = crate::emerge_guard::assess(args, ctx.cfg.behavior.auto_ask);
    for n in &a.notes {
        eprintln!("port: note: {n}");
    }
    for w in &a.warnings {
        eprintln!("port: WARNING: {w}");
    }
    if a.needs_typed_yes {
        let ok = p.ask("Type 'yes' to run this anyway: ").ok().flatten().map_or(false, |x| x.trim() == "yes");
        if !ok {
            eprintln!("Cancelled; emerge was not started.");
            return Ok(crate::exitcode::CANCELLED);
        }
    }
    if dry_run() {
        println!("Dry run: would execute: emerge {}", a.args.join(" "));
        return Ok(0);
    }
    Ok(ctx.exec.run_inherit("emerge", &a.args)?.code())
}

/// Which installed package owns `path`: read from the vdb's CONTENTS files (no subprocess).
pub fn cmd_belongs(ctx: &Ctx, path: &str) -> Result<i32> {
    let abs = if path.starts_with('/') {
        path.to_string()
    } else {
        std::env::current_dir().map(|d| d.join(path).display().to_string()).unwrap_or_else(|_| path.to_string())
    };
    let mut owners = vdb::owners(&ctx.cfg.paths.vdb, &abs);
    // A symlinked directory on the way (e.g. /lib -> usr/lib) is recorded under its real path.
    if owners.is_empty() {
        if let Ok(real) = std::fs::canonicalize(&abs) {
            let real = real.display().to_string();
            if real != abs {
                owners = vdb::owners(&ctx.cfg.paths.vdb, &real);
            }
        }
    }
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "path": abs, "owners": owners }));
        return Ok(if owners.is_empty() { 1 } else { 0 });
    }
    if owners.is_empty() {
        println!("{abs}: not owned by any installed package");
        return Ok(1);
    }
    for o in owners {
        println!("{o}  ({abs})");
    }
    Ok(0)
}

pub fn cmd_binpkg(ctx: &Ctx, a: &BinpkgAction) -> Result<i32> {
    match a {
        BinpkgAction::Status => {
            print!("{}", binpkg::gather(&ctx.cfg, &ctx.exec).render());
            Ok(0)
        }
    }
}

pub fn cmd_config(ctx: &Ctx, explicit: Option<&std::path::Path>) -> Result<i32> {
    let path = explicit.map(|p| p.to_path_buf()).or_else(Config::default_path);
    println!("# config file: {}", path.map(|p| p.display().to_string()).unwrap_or_else(|| "(none)".into()));
    println!("{}", ctx.cfg.to_toml_like());
    Ok(0)
}

fn words(p: &mut dyn Prompter, q: &str) -> Vec<String> {
    p.ask(q).ok().flatten().unwrap_or_default().split_whitespace().map(String::from).collect()
}

pub fn run_menu_item(ctx: &Ctx, item: MenuItem, p: &mut dyn Prompter, bin: BinpkgMode) -> Result<i32> {
    match item {
        MenuItem::Update => cmd_update(ctx, &UpdateArgs { bin: BinpkgArgs { binpkg: Some(bin), binpkg_only: None }, ..Default::default() }),
        MenuItem::Install => {
            let w = words(p, "Packages to install (names or atoms): ");
            if w.is_empty() { return Ok(0); }
            cmd_install(ctx, &w, false, false, bin, p)
        }
        MenuItem::Remove => {
            let w = words(p, "Packages to remove: ");
            if w.is_empty() { return Ok(0); }
            cmd_remove(ctx, &RemoveArgs { packages: w, deselect_only: false }, p)
        }
        MenuItem::Search => {
            let w = words(p, "Search query: ");
            match w.first() {
                Some(q) => cmd_search(ctx, &SearchArgs { query: q.clone(), limit: 25 }),
                None => Ok(0),
            }
        }
        MenuItem::Inspect => {
            let w = words(p, "Package to inspect: ");
            match w.first() {
                Some(q) => cmd_info(ctx, &InfoArgs { package: q.clone(), deps: false, rdeps: false, uses: false, files: false }, p),
                None => Ok(0),
            }
        }
        MenuItem::History => cmd_history(ctx, &HistoryArgs { limit: 20, native: false }),
        MenuItem::Maintenance => {
            const TOOLS: [&str; 16] = [
                "Dependency cleanup",
                "Preserved library rebuild",
                "Clean distfiles",
                "Health checks",
                "Sync repositories",
                "Rebuild an installed package (choose compiler flags)",
                "Resume an interrupted emerge",
                "Fetch sources first (optionally build offline)",
                "Clean old binary packages",
                "Clean build logs",
                "CPU flags for this machine",
                "Patches (list, add, remove)",
                "Autounmask entries (list, revert, tidy)",
                "Unread news",
                "Bug report (paste-ready)",
                "Doctor (environment check)",
            ];
            p.say("System maintenance:");
            for (i, t) in TOOLS.iter().enumerate() {
                p.say(&format!("  {:>2}. {t}", i + 1));
            }
            let sel = p.ask("Select (e.g. 1 or 1,4; Enter returns): ")?.unwrap_or_default();
            if sel.trim().is_empty() {
                return Ok(0);
            }
            let ix = crate::resolver::selection::parse_selection(&sel, TOOLS.len(), false)?;
            let mut last = 0;
            for i in ix {
                last = match i {
                    1 => cmd_clean(ctx, &CleanArgs::default())?,
                    2 => cmd_clean(ctx, &CleanArgs { preserved: true, ..Default::default() })?,
                    3 => {
                        let deep = yes(p, "Deep clean (keep only files of installed versions)? [y/N] ")?;
                        cmd_clean(ctx, &CleanArgs { distfiles: true, deep, ..Default::default() })?
                    }
                    4 => cmd_check(ctx, false)?,
                    5 => cmd_sync(ctx)?,
                    6 => match words(p, "Installed package to rebuild: ").first() {
                        Some(q) => cmd_rebuild(ctx, q, Vec::new(), p)?,
                        None => 0,
                    },
                    7 => crate::maint::cmd_resume(ctx, false, false, p)?,
                    8 => {
                        let w = words(p, "Packages to fetch (or 'world'): ");
                        if w.is_empty() {
                            0
                        } else {
                            let world = w.len() == 1 && (w[0] == "world" || w[0] == "@world");
                            let build = yes(p, "Then build them with downloads disabled? [y/N] ")?;
                            crate::maint::cmd_fetch(ctx, if world { &[] } else { &w }, world, build, p)?
                        }
                    }
                    9 => {
                        let deep = yes(p, "Deep clean (keep only binaries of installed versions)? [y/N] ")?;
                        cmd_clean(ctx, &CleanArgs { binpkgs: true, deep, ..Default::default() })?
                    }
                    10 => cmd_clean(ctx, &CleanArgs { logs: true, ..Default::default() })?,
                    11 => crate::maint::cmd_cpuflags(ctx)?,
                    12 => {
                        crate::patches::cmd_patch_list(ctx)?;
                        let w = words(p, "a <package> <file> to add, r <number> to remove, Enter returns: ");
                        match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                            ["a", pkg, file] => crate::patches::cmd_patch_add(ctx, pkg, std::path::Path::new(file), false, p)?,
                            ["r", target] => crate::patches::cmd_patch_remove(ctx, target, p)?,
                            _ => 0,
                        }
                    }
                    13 => {
                        cmd_autounmask(ctx, &AutounmaskArgs { action: Some(crate::cli::AutounmaskAction::List), packages: vec![], revert: false, list: false, tidy: false }, p)?;
                        let w = words(p, "r <number|package> to revert, t to tidy, Enter returns: ");
                        let action = match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                            ["r", rest @ ..] if !rest.is_empty() => Some(crate::cli::AutounmaskAction::Revert { targets: rest.iter().map(|s| s.to_string()).collect(), all: false }),
                            ["t"] => Some(crate::cli::AutounmaskAction::Tidy),
                            _ => None,
                        };
                        match action {
                            Some(a) => cmd_autounmask(ctx, &AutounmaskArgs { action: Some(a), packages: vec![], revert: false, list: false, tidy: false }, p)?,
                            None => 0,
                        }
                    }
                    14 => cmd_news(ctx)?,
                    15 => crate::extras::cmd_doctor_report(ctx, None)?,
                    _ => crate::extras::cmd_doctor(ctx)?,
                };
                if last != 0 && ctx.cfg.behavior.stop_on_failure { break; }
            }
            Ok(last)
        }
        MenuItem::UseFlags => {
            let Some(pkg) = words(p, "Package: ").first().cloned() else { return Ok(0) };
            crate::maint::cmd_use(ctx, &pkg, &[], false, p)?;
            let changes = words(p, "Changes (+flag -flag; Enter for none): ");
            if changes.is_empty() {
                return Ok(0);
            }
            crate::maint::cmd_use(ctx, &pkg, &changes, false, p)
        }
        MenuItem::Variants => {
            crate::variants::cmd_list(ctx)?;
            let w = words(p, "Package to build two variants of (or: pick <pkg> <name> | bench <pkg> | drop <pkg>; Enter returns): ");
            let after = crate::variants::After::default();
            match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                [] => Ok(0),
                ["pick", pkg, name] => crate::variants::cmd_pick(ctx, pkg, name, p),
                ["bench", pkg] => crate::variants::cmd_bench(ctx, pkg, &after, p),
                ["drop", pkg] => crate::variants::cmd_drop(ctx, pkg, None, p),
                [pkg] => crate::variants::cmd_variant(ctx, pkg, None, &after, p),
                _ => {
                    p.say("Not understood; nothing was run.");
                    Ok(0)
                }
            }
        }
        MenuItem::Overlays => {
            crate::maint::cmd_overlay_list(ctx, false, None)?;
            let w = words(p, "e <name> to enable, d <name> to disable, a [word] to list available, Enter returns: ");
            match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["e", names @ ..] if !names.is_empty() => crate::maint::cmd_overlay_enable(ctx, &names.iter().map(|s| s.to_string()).collect::<Vec<_>>(), p),
                ["d", names @ ..] if !names.is_empty() => crate::maint::cmd_overlay_disable(ctx, &names.iter().map(|s| s.to_string()).collect::<Vec<_>>(), false, p),
                ["a"] => crate::maint::cmd_overlay_list(ctx, true, None),
                ["a", word] => crate::maint::cmd_overlay_list(ctx, true, Some(word)),
                _ => Ok(0),
            }
        }
        MenuItem::RawEmerge => {
            let w = words(p, "emerge arguments: ");
            cmd_raw_emerge(ctx, &w)
        }
        MenuItem::Exit => Ok(0),
    }
}

#[cfg(feature = "tui")]
fn run_dashboard(ctx: &Ctx) -> Result<i32> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("port: the interactive interface needs a terminal. See `port --help` for direct commands.");
        return Ok(2);
    }
    crate::timing::mark("dashboard start");
    // Checks run in the background: the screen appears immediately and fills in as results arrive.
    let mut feed = if ctx.cfg.preflight.enabled && !ctx.no_tui {
        let state = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
        let (rx, expected) = crate::preflight::spawn_all(&ctx.cfg, &ctx.exec, std::time::Duration::from_secs(ctx.cfg.preflight.timeout_secs), state);
        let c = ctx.cfg.clone();
        let (euid, no_tui) = (ctx.euid, ctx.no_tui);
        Some(ui::app::Feed {
            rx,
            expected,
            banner: Box::new(move |facts| larry_banner_for(&c, euid, no_tui, facts)),
        })
    } else {
        None
    };
    let banner = larry_banner(ctx, &[]);
    let theme = load_theme(ctx);
    let mut p = StdioPrompter;
    let mut bin = ctx.cfg.binpkg.mode;
    loop {
        let Some(items) = ui::app::pick_actions(&theme, &mut bin, banner.clone(), ctx.cfg.interface.mouse, feed.take(), ctx.euid != 0 && ctx.cfg.behavior.elevation != crate::config::Elevation::None)? else { return Ok(0) };
        if ctx.euid != 0 && items.iter().any(|i| i.needs_root()) {
            // Needs root: re-run this queue through sudo/doas on this terminal. The tool asks for the
            // password itself; afterwards we are back here.
            elevate_queue(ctx, &items, bin);
        } else {
            run_items(ctx, &items, &mut p, bin);
        }
        match p.ask("\nPress Enter to return to the menu (q to quit): ")? {
            Some(a) if a.trim().eq_ignore_ascii_case("q") => return Ok(0),
            None => return Ok(0),
            _ => {}
        }
    }
}

/// Bare `port`: a short numbered menu on a terminal, plain help otherwise (scripts, cron). Never a
/// full-screen interface; that is `portui`.
fn run_text_menu(ctx: &Ctx) -> Result<i32> {
    use std::io::Write;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        crate::entry::command().print_help()?;
        println!();
        return Ok(0);
    }
    for l in larry_banner(ctx, &[]) {
        println!("{l}");
    }
    println!("port — choose actions (e.g. 1 or 1,4; Enter or q quits). Full-screen dashboard: portui\n");
    let items = &ui::menu::ITEMS;
    for (i, (m, label)) in items.iter().enumerate() {
        let tag = if ctx.euid != 0 && m.needs_root() { "  [root]" } else { "" };
        println!("  {:>2}. {label}{tag}", i + 1);
    }
    print!("\n> ");
    std::io::stdout().flush()?;
    let mut p = StdioPrompter;
    let Some(answer) = p.ask("")? else { return Ok(0) };
    let a = answer.trim();
    if a.is_empty() || a.eq_ignore_ascii_case("q") {
        return Ok(0);
    }
    let picked = ui::menu::parse_queue_groups(a)?;
    if picked.contains(&MenuItem::Exit) {
        return Ok(0);
    }
    let bin = ctx.cfg.binpkg.mode;
    if ctx.euid != 0 && picked.iter().any(|i| i.needs_root()) {
        return Ok(elevate_queue(ctx, &picked, bin).unwrap_or(crate::exitcode::PRECONDITION));
    }
    run_items(ctx, &picked, &mut p, bin);
    Ok(0)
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
            &install::InstallOptions { pretend: a.pretend, binpkg: a.bin.resolve(ctx.cfg.binpkg.mode), reinstall: a.reinstall, autounmask: !a.no_autounmask },
            &mut p,
        ),
        Some(Command::Remove(a)) => cmd_remove(ctx, &a, &mut p),
        Some(Command::Search(a)) => cmd_search(ctx, &a),
        Some(Command::Info(a)) => cmd_info(ctx, &a, &mut p),
        Some(Command::History(a)) => cmd_history(ctx, &a),
        Some(Command::Check(a)) => cmd_check(ctx, a.full),
        Some(Command::Clean(a)) => cmd_clean(ctx, &a),
        Some(Command::Sync) => cmd_sync(ctx),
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
        Some(Command::Security) => crate::extras::cmd_security(ctx),
        Some(Command::Moo) => crate::extras::cmd_moo(),
        Some(Command::Tip) => crate::extras::cmd_tip(),
        Some(Command::Completions { shell }) => {
            let mut c = crate::entry::command();
            clap_complete::generate(shell, &mut c, crate::entry::bin_name(), &mut std::io::stdout());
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
        Some(Command::News) => cmd_news(ctx),
        Some(Command::Debug { action: crate::cli::DebugAction::Vdb { package } }) => cmd_debug_vdb(ctx, &package),
        Some(Command::Resume { skipfirst, list }) => crate::maint::cmd_resume(ctx, skipfirst, list, &mut p),
        Some(Command::Fetch { packages, world, build }) => crate::maint::cmd_fetch(ctx, &packages, world, build, &mut p),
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


pub(crate) fn portage_dir(ctx: &Ctx) -> std::path::PathBuf {
    ctx.cfg.paths.etc_dir.join("portage")
}

/// Asks Portage what it would need (read-only), shows the exact config lines, and applies
/// them only after confirmation. Returns false when the user declines or nothing can proceed.
/// Outcome of the explicit autounmask check (`port autounmask <pkgs>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmask {
    /// Nothing (more) is needed.
    Ready,
    /// The user declined the changes.
    Declined,
    /// Portage cannot install it, and no config change would help (explained already).
    Impossible,
}

pub fn ensure_unmasked(ctx: &Ctx, atoms: &[String], p: &mut dyn Prompter) -> Result<Unmask> {
    require_tool(&ctx.exec, "emerge", "Portage is required.")?;
    for _round in 0..5 {
        let r = run_headless(&ctx.exec, "emerge", &autounmask::preview_args(atoms), &[], None)?;
        let changes = autounmask::parse(&r.lines);
        if changes.is_empty() {
            if r.code != 0 && ctx.cfg.install.explain_failures {
                let ds = workflow::diagnose::analyze(&r.lines, &[]);
                if !ds.is_empty() {
                    p.say(&format!("\nPortage cannot install this, and no config change would help:{}", workflow::diagnose::render(&ds)));
                    return Ok(Unmask::Impossible);
                }
            }
            return Ok(Unmask::Ready);
        }
        match offer_changes(ctx, &changes, p, false)? {
            Consent::Nothing => {
                p.say("Portage still reports needed changes, but they are already present in your config. Not changing anything.");
                return Ok(Unmask::Ready);
            }
            Consent::Declined | Consent::OneShot(_) => return Ok(Unmask::Declined),
            Consent::Applied { .. } => p.say("Applied. Re-checking..."),
        }
    }
    Ok(Unmask::Ready)
}

pub fn cmd_autounmask(ctx: &Ctx, a: &AutounmaskArgs, p: &mut dyn Prompter) -> Result<i32> {
    use crate::cli::AutounmaskAction as A;
    let action = match (&a.action, a.list, a.tidy, a.revert) {
        (Some(x), ..) => Some(x.clone()),
        (None, true, _, _) => Some(A::List),
        (None, _, true, _) => Some(A::Tidy),
        (None, _, _, true) => Some(A::Revert { targets: Vec::new(), all: true }),
        _ => None,
    };
    let invocation = match &action {
        Some(A::List) => "autounmask list".to_string(),
        Some(A::Tidy) => "autounmask tidy".into(),
        Some(A::Revert { targets, all }) => format!("autounmask revert {}", if *all { "--all".to_string() } else { targets.join(" ") }),
        None => format!("autounmask {}", a.packages.join(" ")),
    };
    if action != Some(A::List) {
        require_root(ctx.euid, "autounmask", &invocation)?;
    }
    let pd = portage_dir(ctx);
    match action {
        Some(A::List) => autounmask_list(ctx),
        Some(A::Tidy) => {
            let roots = autounmask::repo_roots(&pd, &ctx.cfg.paths.repos_dir);
            let vdb = ctx.cfg.paths.vdb.clone();
            let stale = |e: &str| autounmask::is_stale(e, &roots, &vdb);
            let found = autounmask::tidy(&pd, &stale, false)?;
            if found.is_empty() {
                println!("Nothing to tidy: every entry port added still matches an available or installed package.");
                return Ok(0);
            }
            println!("Entries port added that no longer match any available or installed version:");
            for (f, entries) in &found {
                println!("  {}:", f.display());
                for e in entries {
                    println!("    {e}");
                }
            }
            if dry_run() {
                println!("Dry run: nothing was changed.");
                return Ok(0);
            }
            if !yes(p, "Remove these entries? [y/N] ")? {
                println!("Nothing was changed.");
                return Ok(crate::exitcode::CANCELLED);
            }
            let removed = autounmask::tidy(&pd, &stale, true)?;
            journal_removed(ctx, &removed, "tidy");
            println!("Removed.");
            Ok(0)
        }
        Some(A::Revert { targets, all }) => autounmask_revert(ctx, &targets, all, p),
        None => {
            if a.packages.is_empty() {
                anyhow::bail!("give packages to check, or use: port autounmask list | revert | tidy");
            }
            let atoms = resolve(ctx, &a.packages, false, p)?;
            Ok(match ensure_unmasked(ctx, &atoms, p)? {
                Unmask::Ready => {
                    println!("No further configuration changes are needed for: {}", atoms.join(" "));
                    0
                }
                Unmask::Declined => {
                    println!("Declined; nothing was changed.");
                    crate::exitcode::CANCELLED
                }
                Unmask::Impossible => {
                    println!("Nothing was changed.");
                    1
                }
            })
        }
    }
}

/// Marks journal entries whose lines were just removed.
fn journal_removed(ctx: &Ctx, removed: &[(std::path::PathBuf, Vec<String>)], reason: &str) {
    let entries = config_journal::load(&change_journal(ctx));
    for (f, lines) in removed {
        for l in lines {
            for e in entries.iter().filter(|e| &e.file == f && &e.entry == l) {
                journal_event(ctx, e.id, "removed", |x| x.reason = reason.into());
            }
            println!("  - removed {l}  ({})", f.display());
        }
    }
}

/// An entry in a port block: file, entry line, journal record (if any).
type Row = (std::path::PathBuf, String, Option<config_journal::Entry>);

/// Block entries with their journal record (if any), plus journaled entries no longer in a block.
fn autounmask_rows(ctx: &Ctx) -> (Vec<Row>, Vec<config_journal::Entry>) {
    let pd = portage_dir(ctx);
    let journal = config_journal::load(&change_journal(ctx));
    let mut rows = Vec::new();
    for (f, entries) in autounmask::list_entries(&pd) {
        for e in entries {
            let rec = journal.iter().rev().find(|j| j.file == f && j.entry == e).cloned();
            rows.push((f.clone(), e, rec));
        }
    }
    // user patches are journaled too but are files, not block lines: `port patch list` shows them
    let gone: Vec<config_journal::Entry> = journal.into_iter().filter(|j| j.kind != "patch" && !rows.iter().any(|(f, e, _)| *f == j.file && *e == j.entry)).collect();
    (rows, gone)
}

fn autounmask_list(ctx: &Ctx) -> Result<i32> {
    use crate::runner::logging::civil_from_epoch;
    let (rows, gone) = autounmask_rows(ctx);
    if crate::jsonout::on() {
        let row = |f: &std::path::Path, e: &str, r: Option<&config_journal::Entry>, present: bool| {
            serde_json::json!({
                "id": r.map(|r| r.id),
                "file": f.display().to_string(),
                "entry": e,
                "kind": r.map(|r| r.kind.clone()).or_else(|| autounmask::Kind::of_path(&portage_dir(ctx), f).map(|k| k.name().to_string())),
                "mode": r.map(|r| r.mode.name()),
                "created": r.map(|r| r.created),
                "build_result": r.and_then(|r| r.result.clone()),
                "present": present,
            })
        };
        let mut v: Vec<serde_json::Value> = rows.iter().map(|(f, e, r)| row(f, e, r.as_ref(), true)).collect();
        v.extend(gone.iter().map(|j| row(&j.file, &j.entry, Some(j), false)));
        crate::jsonout::emit(&serde_json::json!({ "entries": v }));
        return Ok(0);
    }
    if rows.is_empty() && gone.is_empty() {
        println!("No entries added by port under {}.", portage_dir(ctx).display());
        return Ok(0);
    }
    let mut last: Option<&std::path::PathBuf> = None;
    for (f, e, r) in &rows {
        if last != Some(f) {
            println!("{}:", f.display());
            last = Some(f);
        }
        match r {
            Some(r) => {
                let (y, mo, d, h, mi, _) = civil_from_epoch(r.created);
                println!("  #{:<4} {:<40} {:<10} {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}  build: {}", r.id, e, r.mode.name(), r.result.as_deref().unwrap_or("-"));
            }
            None => println!("  {:<5} {:<40} (not journaled: written by an older port)", "-", e),
        }
    }
    if !gone.is_empty() {
        println!("\nJournaled but no longer in the file (edited by hand?):");
        print!("{}", config_journal::render(&gone));
    }
    println!("\nRemove with:  sudo port autounmask revert <number | entry | category/package>   (or --all)");
    Ok(0)
}

fn autounmask_revert(ctx: &Ctx, targets: &[String], all: bool, p: &mut dyn Prompter) -> Result<i32> {
    let pd = portage_dir(ctx);
    let (rows, _) = autounmask_rows(ctx);
    let matches = |t: &str, e: &str, r: &Option<config_journal::Entry>| -> bool {
        let num = t.trim_start_matches('#');
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return r.as_ref().map_or(false, |r| r.id.to_string() == num);
        }
        e == t || autounmask::parse_atom(e.split_whitespace().next().unwrap_or("")).map_or(false, |a| a.cp == t)
    };
    let picked: Vec<&Row> =
        rows.iter().filter(|(_, e, r)| all || targets.iter().any(|t| matches(t, e, r))).collect();
    if picked.is_empty() {
        println!("No entry added by port matches {}. See: port autounmask list", if all { "--all".to_string() } else { targets.join(" ") });
        return Ok(if all { 0 } else { crate::exitcode::PRECONDITION });
    }
    println!("Entries to remove:");
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let mut risky = false;
    for (f, e, r) in &picked {
        println!("  {}{}  ({})", r.as_ref().map(|r| format!("#{} ", r.id)).unwrap_or_default(), e, f.display());
        let kind = autounmask::Kind::of_path(&pd, f);
        if matches!(kind, Some(autounmask::Kind::Keyword) | Some(autounmask::Kind::Mask)) {
            if let Some(a) = autounmask::parse_atom(e.split_whitespace().next().unwrap_or("")) {
                let have = vdb::versions_of(&installed, &a.cp);
                if !have.is_empty() {
                    risky = true;
                    println!("      ! {} is installed ({}): the next @world update will try to downgrade it or report a conflict", a.cp, have.join(", "));
                }
            }
        }
    }
    if dry_run() {
        println!("Dry run: nothing was changed.");
        return Ok(0);
    }
    if !yes(p, if risky { "Remove them anyway? [y/N] " } else { "Remove them? [y/N] " })? {
        println!("Nothing was changed.");
        return Ok(crate::exitcode::CANCELLED);
    }
    let sel: Vec<(std::path::PathBuf, String)> = picked.iter().map(|(f, e, _)| (f.clone(), e.clone())).collect();
    let removed = autounmask::remove_entries(&pd, &|f, l| sel.iter().any(|(sf, se)| sf == f && se == l), true)?;
    journal_removed(ctx, &removed, "revert");
    if all {
        autounmask::revert(&pd)?; // also drops empty or unterminated leftovers
    }
    Ok(0)
}

/// Journal locations: the primary (written) first, then the legacy per-user directory (read only).
fn journal_files(ctx: &Ctx) -> Vec<std::path::PathBuf> {
    match &ctx.cfg.paths.state_dir {
        Some(d) => vec![journal::path_in(d)],
        None => vec![
            journal::path_in(std::path::Path::new(crate::runner::logging::SYSTEM_STATE_DIR)),
            journal::path_in(&crate::runner::logging::default_state_dir()),
        ],
    }
}

fn journal_load(ctx: &Ctx) -> Vec<journal::Record> {
    journal::load_all(&journal_files(ctx))
}

/// Writes to the primary journal; falls back to the legacy one if that is not writable.
fn journal_write(ctx: &Ctx, r: &journal::Record) -> std::io::Result<std::path::PathBuf> {
    let mut last = None;
    for p in journal_files(ctx) {
        match journal::append_with_limit(&p, r, ctx.cfg.history.max_bytes) {
            Ok(()) => return Ok(p),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "no journal location")))
}

fn print_journal(ctx: &Ctx, limit: usize) {
    let recs = journal_load(ctx);
    if !recs.is_empty() {
        println!("\n{}", journal::render(&recs, limit));
    }
    let state = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    let acts = workflow::actions::load(&workflow::actions::path_in(&state));
    if !acts.is_empty() {
        print!("\n{}", workflow::actions::render(&acts, limit));
    }
}

fn pick_one<T: Clone>(p: &mut dyn Prompter, title: &str, labels: &[String], items: &[T]) -> Result<T> {
    p.say(&format!("{title}\n"));
    for (i, l) in labels.iter().enumerate() {
        p.say(&format!("  {:>2}. {l}", i + 1));
    }
    loop {
        let Some(a) = p.ask("Select one (q to cancel):\n> ")? else { return Err(PortError::Cancelled.into()) };
        if matches!(a.trim(), "" | "q" | "Q") {
            return Err(PortError::Cancelled.into());
        }
        match crate::resolver::selection::parse_selection(&a, items.len(), false) {
            Ok(ix) if ix.len() == 1 => return Ok(items[ix[0] - 1].clone()),
            Ok(_) => p.say("Choose exactly one."),
            Err(e) => p.say(&e.to_string()),
        }
    }
}

/// Finds exactly one installed instance (version + slot + repo); never picks arbitrarily.
pub fn select_target(ctx: &Ctx, installed: &[vdb::InstalledPkg], query: &str, p: &mut dyn Prompter) -> Result<rebuild::Target> {
    crate::resolver::validate_query(query)?;
    let mut q = rebuild::parse_query(query);
    if !is_atom(query) {
        let opts = ResolverOptions::from_config(&ctx.cfg.resolver);
        let atoms = resolve_all(&VdbSource { installed }, installed, &[query.to_string()], &opts, p)?;
        if atoms.len() != 1 {
            anyhow::bail!("select exactly one installed package");
        }
        q = rebuild::parse_query(&atoms[0]);
    }
    let found = rebuild::matching_instances(installed, &q);
    match found.len() {
        0 => return Err(PortError::Precondition(format!("{} is not installed (port rebuild only works on installed packages)", q.cat_pn)).into()),
        1 => found.into_iter().next().ok_or_else(|| anyhow::anyhow!("internal: lost the match")),
        _ => {
            let labels: Vec<String> = found.iter().map(|t| t.label()).collect();
            pick_one(p, &format!("Several installed instances of {} match; choose one (or give a more specific atom):", q.cat_pn), &labels, &found)
        }
    }
}

/// `overrides`: Some(non-empty) from flags; empty => interactive chooser.
pub fn cmd_rebuild(ctx: &Ctx, package: &str, overrides: Vec<rebuild::Override>, p: &mut dyn Prompter) -> Result<i32> {
    cmd_rebuild_opts(ctx, package, overrides, false, p)
}

/// `trust_global`: allow append mode to use the global flag value even when a package.env
/// override for the target exists and its effective value cannot be read.
pub fn cmd_rebuild_opts(ctx: &Ctx, package: &str, overrides: Vec<rebuild::Override>, trust_global: bool, p: &mut dyn Prompter) -> Result<i32> {
    require_root(ctx.euid, "rebuild", &format!("rebuild {package}"))?;
    require_tool(&ctx.exec, "emerge", "Portage is required.")?;
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let target = match select_target(ctx, &installed, package, p) {
        Ok(t) => t,
        Err(e) if matches!(e.downcast_ref::<PortError>(), Some(PortError::Cancelled)) => {
            println!("Cancelled; nothing was changed.");
            return Ok(crate::exitcode::CANCELLED);
        }
        Err(e) => return Err(e),
    };
    let overrides = if overrides.is_empty() {
        if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
            anyhow::bail!("no flags given and no terminal for the interactive chooser; pass e.g. --cflags \"-O3\" or --append-cflags \"-flto\"");
        }
        let tc = crate::backend::portageq::probe(&ctx.exec);
        #[cfg(feature = "tui")]
        let picked = if crate::entry::frontend() == Frontend::Tui { ui::flags::run_wizard(&load_theme(ctx), &tc, &target.label())? } else { rebuild::text_wizard(p, &tc, &target.label())? };
        #[cfg(not(feature = "tui"))]
        let picked = rebuild::text_wizard(p, &tc, &target.label())?;
        match picked {
            Some(c) => c.overrides(&tc),
            None => {
                println!("Cancelled; nothing was changed.");
                return Ok(crate::exitcode::CANCELLED);
            }
        }
    } else {
        overrides
    };
    // The exact installed version must still exist; never substitute another one.
    // Use the most specific atom Portage itself confirms for exactly this version.
    let target = {
        let mut chosen: Option<rebuild::Target> = None;
        let mut tried: Vec<String> = Vec::new();
        for t in target.atom_candidates() {
            match crate::backend::portageq::best_visible(&ctx.exec, &t.atom()) {
                Ok(Some(cpv)) if cpv.split(':').next().map(str::trim) == Some(target.cpv().as_str()) => {
                    chosen = Some(t);
                    break;
                }
                Ok(Some(other)) => tried.push(format!("{} -> {}", t.atom(), other.trim())),
                Ok(None) => tried.push(format!("{} -> no visible ebuild", t.atom())),
                Err(_) => {
                    chosen = Some(target.clone()); // portageq unavailable: let emerge decide
                    break;
                }
            }
        }
        match chosen {
            Some(t) => t,
            None => return Err(PortError::Precondition(format!(
                "Portage has no visible ebuild for exactly {} (removed from the repository, or masked/not keyworded). port will not rebuild a different version.\n  checked by portageq best_visible:\n    {}\nIf it is only masked, try: sudo port autounmask '={}'",
                target.cpv(),
                tried.join("\n    "),
                target.cpv()
            )).into()),
        }
    };
    let etc_portage = ctx.cfg.paths.etc_dir.join("portage");
    let eff = rebuild::compute_effective(&overrides, &|v| {
        crate::backend::effective::effective_value(&ctx.exec, &etc_portage, &target.cat_pn, &target.atom(), v, trust_global)
    })?;
    let mut policy = rebuild::source_policy(crate::backend::portageq::envvar(&ctx.exec, "EMERGE_DEFAULT_OPTS"));
    if let Some(b) = crate::preflight::free_bytes(&ctx.cfg.paths.portage_tmpdir) {
        if b < crate::preflight::LOW_DISK_BYTES {
            eprintln!("port: WARNING: only {} free in {}; large packages can fail mid-build", crate::workflow::clean_report::human(b), ctx.cfg.paths.portage_tmpdir.display());
        }
    }
    // One genuine safety review: `emerge --pretend` with the exact same arguments. If Portage has
    // no ebuild for the fully qualified atom, the same version is tried less qualified (never another version).
    if let Ok(v) = ctx.exec.capture_env("emerge", &["--version".into()], &[("LC_ALL".into(), "C".into())]) {
        crate::workflow::preview::warn_once(&v.stdout);
    }
    let mut target = target;
    let mut pretend_out = None;
    let cands = target.atom_candidates();
    // Variant A: explicit --usepkg=n-style flags. Variant B (only if A is rejected): without them.
    let mut variants = vec![policy.clone()];
    let mut b = policy.clone();
    b.omit_source_flags = true;
    variants.push(b);
    let mut last_fail: Vec<String> = Vec::new();
    'variants: for (vi, var) in variants.iter().enumerate() {
        for (i, cand) in cands.iter().enumerate() {
            let argv = rebuild::pretend_args(cand, var);
            let r = ctx
                .exec
                .capture_env("emerge", &argv, &[("LC_ALL".into(), "C".into())])
                .map_err(|e| PortError::Precondition(format!("emerge --pretend could not run: {e}")))?;
            let raw = format!("{}{}", r.stdout, r.stderr);
            if r.outcome.success() {
                if vi == 1 {
                    println!("note: Portage rejected the explicit --usepkg=n/--usepkgonly=n/--getbinpkg=n/--getbinpkgonly=n/--buildpkg=n flags here; using the plain source-build variant (FEATURES=-buildpkg keeps this build out of PKGDIR).");
                }
                policy = var.clone();
                target = cand.clone();
                pretend_out = Some(r.stdout);
                break 'variants;
            }
            if raw.contains("no ebuilds to satisfy") {
                last_fail.push(format!("emerge {}", argv.join(" ")));
                if i + 1 < cands.len() {
                    continue; // same version, less qualified atom
                }
                if vi + 1 < variants.len() {
                    continue 'variants; // same atoms, fewer flags
                }
            }
            println!("{raw}");
            return Err(PortError::Precondition(format!(
                "emerge --pretend failed (exit {}); nothing was changed.\n  last command: emerge {}\n  tried atoms: {}\n  commands that Portage rejected:\n    {}\n  next step: run `emerge -pv {}` by hand; if that also says there is no ebuild, the installed version is no longer visible in your tree (masked, removed or not keyworded)",
                r.outcome.code(),
                argv.join(" "),
                cands.iter().map(|c| c.atom()).collect::<Vec<_>>().join(" , "),
                last_fail.join("\n    "),
                cands[cands.len() - 1].atom()
            )).into());
        }
    }
    let pretend_stdout = pretend_out.unwrap_or_default();
    let plan = match crate::workflow::preview::parse(&pretend_stdout) {
        Ok(pl) => pl,
        Err(e) => {
            println!("{}", e.raw);
            return Err(PortError::Parse(format!("{e}; the raw output is shown above; nothing was changed")).into());
        }
    };
    if plan.entries.is_empty() {
        return Err(PortError::Precondition(format!("Portage plans nothing to merge for {}; nothing was changed", target.cat_pn)).into());
    }
    let buckets = crate::workflow::preview::bucket(&plan, &target.cat_pn);
    let argv = rebuild::emerge_args(&target, ctx.cfg.output.quiet_build, &policy);
    println!("{}", rebuild::preview(package, &target, &eff, &policy, &argv));
    {
        // plain-language notes: which duplicate flag wins, risky choices, and Rust/Go packages
        let mut notes: std::collections::BTreeMap<String, Vec<&str>> = std::collections::BTreeMap::new();
        for e in &eff {
            for n in rebuild::flag_notes(&e.value) {
                notes.entry(n).or_default().push(e.var.name());
            }
        }
        for (n, vars) in &notes {
            println!("  note ({}): {n}", vars.join(", "));
        }
        let (cat, pn) = target.cat_pn.split_once('/').unwrap_or(("", &target.cat_pn));
        let inherited = std::fs::read_to_string(vdb::pkg_dir(&ctx.cfg.paths.vdb, cat, pn, &target.version).join("INHERITED")).unwrap_or_default();
        if let Some(n) = rebuild::ecosystem_note(&inherited) {
            println!("  note: {n}");
        }
        if !notes.is_empty() || !inherited.is_empty() {
            println!();
        }
    }
    println!("{}", crate::workflow::preview::render(&plan, &buckets));
    {
        let state = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
        let hist = crate::backend::emergelog::durations(&ctx.cfg.paths.emerge_log, &state);
        let names: Vec<String> = buckets.target.iter().chain(buckets.expected.iter()).map(|e| e.cat_pn.clone()).collect();
        println!("{}\n", crate::extras::render_eta(&crate::extras::eta(&hist, &names)));
    }
    if dry_run() {
        println!("Dry run: nothing was changed.");
        return Ok(0);
    }
    let yes = if buckets.unexpected.is_empty() {
        p.ask("Rebuild now with these settings? [y/N] ")?.map_or(false, |a| matches!(a.to_lowercase().as_str(), "y" | "yes"))
    } else {
        p.ask("Unexpected packages are included. Type 'yes' to continue: ")?.map_or(false, |a| a.to_lowercase() == "yes")
    };
    if !yes {
        println!("Cancelled; nothing was changed.");
        return Ok(crate::exitcode::CANCELLED);
    }

    let start = crate::runner::logging::now_secs_pub();
    let mut rec = journal::Record {
        id: format!("{start}-{}", std::process::id()),
        state: "started".into(),
        requested: package.to_string(),
        installed_version: target.version.clone(),
        slot: target.slot.clone(),
        atom: target.atom(),
        start,
        overrides: eff
            .iter()
            .map(|e| journal::OverrideRec { var: e.var.name().into(), mode: e.mode.name().into(), value: e.given.clone(), effective: e.value.clone() })
            .collect(),
        ..Default::default()
    };
    if let Err(e) = journal_write(ctx, &rec) {
        eprintln!("warning: could not write the rebuild journal: {e}");
    }
    // Same version, progressively less qualified atoms, only if emerge says it has no ebuild
    // for the more specific form. Never changes the version.
    let cands = target.atom_candidates();
    let mut idx = 0;
    let mut used;
    let result = loop {
        used = cands[idx].clone();
        let wf = || rebuild::build(&used, &eff, &ctx.cfg, &policy);
        let r = run_with_autounmask(ctx, &wf, true, p);
        let no_ebuild = matches!(&r, Ok(x) if x.code != 0 && x.lines.iter().any(|l| l.contains("no ebuilds to satisfy")));
        if no_ebuild && idx + 1 < cands.len() {
            println!("\nEmerge rejected {}; retrying the same version as {}\n", used.atom(), cands[idx + 1].atom());
            idx += 1;
            continue;
        }
        break r;
    };
    rec.atom = used.atom();
    let target = used;
    rec.end = crate::runner::logging::now_secs_pub();
    let (code, state) = match &result {
        Ok(r) => {
            rec.log = r.log.clone().unwrap_or_default();
            let st = match r.report.status_of(rebuild::STEP) {
                Some(workflow::StepStatus::Succeeded) => "success",
                Some(workflow::StepStatus::Declined) => "declined",
                Some(workflow::StepStatus::Cancelled) => "cancelled",
                _ => "failed",
            };
            (r.code, st)
        }
        Err(_) => (1, "failed"),
    };
    if let Ok(r) = &result {
        if code != 0 && r.lines.iter().any(|l| l.contains("no ebuilds to satisfy")) {
            println!(
                "\nPortage found no ebuild for {}. Compare with:\n  portageq best_visible / '={}'\n  emerge -pv '={}'\nThe installed version is probably gone from the repository; port will not substitute another version.",
                target.atom(),
                target.cpv(),
                target.cpv()
            );
        }
    }
    if let Ok(r) = &result {
        if code != 0 && state == "failed" {
            let (pkg, tail) = rebuild::failure_summary(&r.lines, 20);
            println!("\nRebuild FAILED (exit {code}){}", pkg.map(|p| format!(" in {p}")).unwrap_or_default());
            for l in tail {
                println!("  | {l}");
            }
            if let Some(log) = &r.log {
                println!("  full log: {log}");
            }
        }
    }
    rec.exit = code;
    rec.state = state.into();
    if state == "success" {
        let (cat, pn) = target.cat_pn.split_once('/').unwrap_or(("", &target.cat_pn));
        let dir = vdb::pkg_dir(&ctx.cfg.paths.vdb, cat, pn, &target.version);
        rec.recorded = eff
            .iter()
            .map(|e| match vdb::recorded_flag(&dir, e.var.name()) {
                Some((src, v)) => journal::RecordedRec { var: e.var.name().into(), recorded: v, source: src.display().to_string() },
                None => journal::RecordedRec { var: e.var.name().into(), recorded: "unavailable".into(), source: String::new() },
            })
            .collect();
    }
    if let Err(e) = journal_write(ctx, &rec) {
        eprintln!("warning: could not update the rebuild journal: {e}");
    }
    result?;
    Ok(code)
}

/// Read-only: did the last port rebuild of this package really replace it, with the requested flags?
pub fn cmd_verify(ctx: &Ctx, a: &VerifyArgs) -> Result<i32> {
    let q = rebuild::parse_query(&a.package);
    let recs = journal_load(ctx);
    let rec = recs
        .iter()
        .filter(|r| r.state != "started" || a.include_interrupted)
        .filter(|r| {
            let c = rebuild::parse_query(&r.atom).cat_pn;
            c == q.cat_pn || c.split('/').nth(1) == Some(q.cat_pn.as_str())
        })
        .max_by_key(|r| r.start);
    let Some(rec) = rec else {
        println!("No port rebuild of '{}' found in the journal ({}).", a.package, journal_files(ctx).iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
        if ctx.euid != 0 {
            println!("Rebuilds made before v0.3.1 were journaled in root's home; try:  sudo port verify {}", a.package);
        }
        let installed = vdb::scan(&ctx.cfg.paths.vdb);
        for t in rebuild::matching_instances(&installed, &q) {
            let dir = ctx.cfg.paths.vdb.join(t.cat_pn.split('/').next().unwrap_or("")).join(format!("{}-{}", t.cat_pn.rsplit('/').next().unwrap_or(""), t.version));
            let e = verify::read_entry(&dir);
            println!("\nInstall record for {}:", t.label());
            println!("  BUILD_TIME: {}", e.build_time.map(verify::utc).unwrap_or_else(|| "(missing)".into()));
            for (k, v) in &e.flags {
                println!("  {k}: {v}");
            }
        }
        return Ok(1);
    };
    let cat_pn = rebuild::parse_query(&rec.atom).cat_pn;
    let (cat, pn) = cat_pn.split_once('/').unwrap_or(("", &cat_pn));
    // The installed instance(s) of this package, any version: an upgrade must be visible.
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let versions: Vec<String> = installed.iter().filter(|p| p.category == cat && p.name == pn && (rec.slot.is_empty() || p.slot == rec.slot)).map(|p| p.version.clone()).collect();
    let entry = verify::read_entry(&ctx.cfg.paths.vdb.join(cat).join(format!("{pn}-{}", versions.first().cloned().unwrap_or_else(|| rec.installed_version.clone()))));
    let checks = verify::verify(rec, &versions, &entry);
    println!("{}", verify::render(rec, &checks));
    Ok(if verify::all_ok(&checks) { 0 } else { 1 })
}

/// Read-only: shows which vdb file each recorded build variable comes from, per installed instance.
pub fn cmd_debug_vdb(ctx: &Ctx, package: &str) -> Result<i32> {
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let found = rebuild::matching_instances(&installed, &resolve_installed_query(&installed, package)?);
    if found.is_empty() {
        return Err(PortError::Precondition(format!("{package} is not installed")).into());
    }
    for t in found {
        let (cat, pn) = t.cat_pn.split_once('/').unwrap_or(("", &t.cat_pn));
        let dir = vdb::pkg_dir(&ctx.cfg.paths.vdb, cat, pn, &t.version);
        println!("{}  ({})", t.label(), dir.display());
        for v in vdb::RECORDED_VARS {
            match vdb::recorded_flag(&dir, v) {
                Some((src, val)) => println!("  {v:<9} {val}\n            from {}", src.display()),
                None => println!("  {v:<9} unavailable (no build-info/{v} and no {v} file)"),
            }
        }
        println!("  (RUSTFLAGS is never recorded by Portage, so a --rustflags rebuild cannot be confirmed from here)");
        println!("  (environment.bz2 is never used: it is the pre-build environment, not the post-filter flags)");
    }
    Ok(0)
}

/// Atoms from the world file; `@sets` are listed separately.
fn read_world(ctx: &Ctx) -> Result<Vec<String>, PortError> {
    let t = std::fs::read_to_string(&ctx.cfg.paths.world_file)
        .map_err(|e| PortError::Precondition(format!("cannot read {}: {e}", ctx.cfg.paths.world_file.display())))?;
    Ok(t.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect())
}

/// Read-only: @world contents with installed version, slot and last build timestamp.
pub fn cmd_world(ctx: &Ctx) -> Result<i32> {
    use std::io::Write;
    let world = read_world(ctx)?;
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    // one index by category/name instead of a scan of every package per @world entry
    let mut by_cp: std::collections::HashMap<String, Vec<vdb::InstalledPkg>> = std::collections::HashMap::new();
    for p in installed {
        by_cp.entry(p.atom()).or_default().push(p);
    }
    let lookup = |atom: &str| -> Vec<rebuild::Target> {
        let q = rebuild::parse_query(atom);
        by_cp.get(&q.cat_pn).map(|v| rebuild::matching_instances(v, &q)).unwrap_or_default()
    };
    // only BUILD_TIME is needed (not every recorded compiler flag)
    let built = |t: &rebuild::Target| {
        let (cat, pn) = t.cat_pn.split_once('/').unwrap_or(("", &t.cat_pn));
        vdb::build_time(&vdb::pkg_dir(&ctx.cfg.paths.vdb, cat, pn, &t.version))
    };
    if crate::jsonout::on() {
        let rows: Vec<serde_json::Value> = world
            .iter()
            .map(|atom| {
                let inst: Vec<serde_json::Value> = if atom.starts_with('@') {
                    Vec::new()
                } else {
                    lookup(atom).iter().map(|t| serde_json::json!({"version": t.version, "slot": t.slot, "build_time": built(t)})).collect()
                };
                serde_json::json!({"atom": atom, "is_set": atom.starts_with('@'), "installed": inst})
            })
            .collect();
        crate::jsonout::emit(&serde_json::json!({"world": rows}));
        return Ok(0);
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    writeln!(out, "{:<40} {:<14} {:<8} {}", "atom", "version", "slot", "last built (UTC)")?;
    for atom in world {
        if atom.starts_with('@') {
            writeln!(out, "{atom:<40} (package set)")?;
            continue;
        }
        let found = lookup(&atom);
        if found.is_empty() {
            writeln!(out, "{atom:<40} {:<14} {:<8} -", "(not installed)", "-")?;
        }
        for t in found {
            writeln!(
                out,
                "{atom:<40} {:<14} {:<8} {}",
                t.version,
                if t.slot.is_empty() { "-" } else { &t.slot },
                built(&t).map(verify::utc).unwrap_or_else(|| "-".into())
            )?;
        }
    }
    out.flush()?;
    Ok(0)
}

/// A bare name (`alacritty`) is matched against installed packages; several categories is an error
/// that lists them. Anything with a `/` is used as given.
pub fn resolve_installed_query(installed: &[vdb::InstalledPkg], text: &str) -> Result<rebuild::Query, PortError> {
    let mut q = rebuild::parse_query(text);
    if q.cat_pn.contains('/') {
        return Ok(q);
    }
    let mut hits: Vec<String> = installed.iter().map(|p| p.atom()).filter(|a| a.split_once('/').map_or(false, |(_, n)| n == q.cat_pn)).collect();
    hits.sort();
    hits.dedup();
    match hits.len() {
        0 => Err(PortError::Precondition(format!("{} is not installed", q.cat_pn))),
        1 => {
            q.cat_pn = hits.remove(0);
            Ok(q)
        }
        _ => Err(PortError::Precondition(format!("{} matches several installed packages: {}; use the full category/name", q.cat_pn, hits.join(", ")))),
    }
}

/// Read-only: explicit @world member, or a dependency of which installed packages.
pub fn cmd_why(ctx: &Ctx, atom: &str) -> Result<i32> {
    use std::io::Write;
    // names and versions are enough here: no SLOT/repository reads for every package
    let installed = vdb::scan_names(&ctx.cfg.paths.vdb);
    let q = resolve_installed_query(&installed, atom)?;
    let found = rebuild::matching_instances(&installed, &q);
    if found.is_empty() {
        if vdb::being_merged(&ctx.cfg.paths.vdb, &q.cat_pn) {
            return Err(PortError::Precondition(format!("{} is being merged right now; ask again when emerge has finished", q.cat_pn)).into());
        }
        return Err(PortError::Precondition(format!("{} is not installed", q.cat_pn)).into());
    }
    let in_world: Vec<String> = read_world(ctx)?
        .into_iter()
        .filter(|w| !w.starts_with('@') && rebuild::parse_query(w).cat_pn == q.cat_pn)
        .collect();
    if !in_world.is_empty() {
        println!("{} is in @world (explicitly installed): {}", q.cat_pn, in_world.join(", "));
    } else {
        println!("{} is not in @world: it is installed as a dependency.", q.cat_pn);
    }
    // Reverse dependencies from the vdb's recorded *DEPEND files (no subprocess).
    let deps = vdb::reverse_deps(&ctx.cfg.paths.vdb, &q.cat_pn);
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if deps.is_empty() {
        writeln!(out, "Nothing installed depends on it.")?;
    } else {
        writeln!(out, "Required by:")?;
        for (cpv, via) in deps {
            writeln!(out, "  {cpv}  ({})", via.join(", "))?;
        }
    }
    out.flush()?;
    Ok(0)
}

/// Unread items from `eselect news list` lines like `  [1]   N  2024-01-02  Title`.
pub fn parse_unread_news(out: &str) -> Vec<(String, String)> {
    out.lines()
        .filter_map(|l| {
            let t = l.trim_start();
            let rest = t.strip_prefix('[')?.split_once(']')?.1.trim_start();
            let rest = rest.strip_prefix('N')?;
            let rest = rest.trim_start();
            let (date, title) = rest.split_once(char::is_whitespace)?;
            (date.len() == 10 && date.as_bytes()[4] == b'-').then(|| (date.to_string(), title.trim().to_string()))
        })
        .collect()
}

/// Read-only: unread news; reading happens in the user's pager via eselect, not inside port.
pub fn cmd_news(ctx: &Ctx) -> Result<i32> {
    require_tool(&ctx.exec, "eselect", "It is needed to list news items.")?;
    // `count new` is what preflight uses and is reliable; `list` can exit non-zero when there is nothing to list.
    let count = ctx.exec.capture("eselect", &["news".into(), "count".into(), "new".into()]).map_err(|e| PortError::Precondition(e.to_string()))?;
    if count.outcome.success() && count.stdout.trim() == "0" {
        if crate::jsonout::on() {
            crate::jsonout::emit(&serde_json::json!({"unread": []}));
        } else {
            println!("No unread news.");
        }
        return Ok(0);
    }
    let r = ctx.exec.capture("eselect", &["news".into(), "list".into()]).map_err(|e| PortError::Precondition(e.to_string()))?;
    let unread = parse_unread_news(&r.stdout);
    if !r.outcome.success() && unread.is_empty() {
        let why = format!("{}{}", r.stdout, r.stderr).trim().to_string();
        return Err(PortError::Precondition(format!("eselect news list failed (exit {}){}", r.outcome.code(), if why.is_empty() { String::new() } else { format!(": {why}") })).into());
    }
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({"unread": unread.iter().map(|(d, t)| serde_json::json!({"date": d, "title": t})).collect::<Vec<_>>()}));
        return Ok(0);
    }
    if unread.is_empty() {
        println!("No unread news.");
        return Ok(0);
    }
    println!("{} unread news item(s):", unread.len());
    for (d, t) in unread {
        println!("  {d}  {t}");
    }
    println!("\nRead them with:  eselect news read");
    Ok(0)
}

fn tuning_path(ctx: &Ctx) -> std::path::PathBuf {
    let dir = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    crate::tune::jsonl_path(&dir)
}

/// Read-only advisor. Prints estimates and never modifies any configuration file.
pub fn cmd_tune(ctx: &Ctx, a: &crate::cli::TuneArgs) -> Result<i32> {
    use crate::cli::TuneProfile;
    let profile = match a.profile {
        TuneProfile::Fast => crate::tune::Profile::Fast,
        TuneProfile::Balanced => crate::tune::Profile::Balanced,
        TuneProfile::Quiet => crate::tune::Profile::Quiet,
    };
    if !ctx.cfg.tuning.collect {
        println!("Collection is off ([tuning] collect = false); showing what is already recorded.");
    }
    let runs = crate::tune::load_runs(&tuning_path(ctx));
    print!("{}", crate::tune::render(&crate::tune::advise(&runs, profile)));
    Ok(0)
}

/// Larry's banner lines for this launch, or empty when Larry is off or has nothing true to say.
fn larry_banner(ctx: &Ctx, facts: &[crate::preflight::Fact]) -> Vec<String> {
    larry_banner_for(&ctx.cfg, ctx.euid, ctx.no_tui, facts)
}

fn larry_banner_for(cfg: &Config, euid: u32, no_tui: bool, facts: &[crate::preflight::Fact]) -> Vec<String> {
    use crate::ui::larry;
    let on = larry::enabled(cfg.interface.larry, no_tui, crate::jsonout::on(), std::io::stdout().is_terminal(), std::env::var_os("NO_COLOR").is_some());
    if !on {
        return Vec::new();
    }
    let conf_dir = if euid == 0 { std::path::PathBuf::from("/etc/port") } else { Config::default_path().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default() };
    let custom = std::fs::read_to_string(conf_dir.join("larry.toml")).map(|t| larry::parse_flavor(&t)).unwrap_or_default();
    let state = cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    let recent_path = state.join("larry.recent");
    let recent = larry::load_recent(&recent_path);
    let day = crate::runner::logging::now_secs_pub() / 86_400;
    let msg = larry::choose(&larry::fact_lines(facts), &larry::flavor_or_default(custom), &recent, &larry::Mood { after_failure: false, destructive: false }, day);
    match msg {
        Some(m) => {
            larry::save_recent(&recent_path, recent, &m);
            larry::render(&m, larry::greeting_name().as_deref())
        }
        None => Vec::new(),
    }
}

/// `theme = "custom"` reads named color slots from `theme.toml` next to the config (never code);
/// a missing or invalid file falls back to the default theme with a warning.
#[cfg(feature = "tui")]
pub fn load_theme(ctx: &Ctx) -> Theme {
    if ctx.cfg.ui.theme != "custom" {
        return Theme::by_name(&ctx.cfg.ui.theme);
    }
    let dir = if ctx.euid == 0 { std::path::PathBuf::from("/etc/port") } else { Config::default_path().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default() };
    match std::fs::read_to_string(dir.join("theme.toml")).map_err(|e| e.to_string()).and_then(|t| Theme::from_toml(&t)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("warning: custom theme ignored ({e})");
            Theme::by_name("catppuccin-mocha")
        }
    }
}

/// Housekeeping after a real run: count merged packages (milestones) and notify after long runs.
fn after_run(ctx: &Ctx, wf: &Workflow, ok: bool, secs: u64, log_offset: u64) {
    let state = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    if ok {
        // only what this run appended: a byte offset, so back-to-back runs never double-count
        let log = crate::backend::emergelog::read_since(&ctx.cfg.paths.emerge_log, log_offset).map(|(t, _)| t).unwrap_or_default();
        let n = crate::extras::completed_between(&log, 0, u64::MAX);
        if let Some(m) = crate::extras::record_merges(&crate::extras::counter_path(&state), n) {
            println!("Milestone: {m} packages merged through port.");
        }
    }
    if crate::notify::should_notify(ctx.cfg.interface.notify, secs) {
        let uid = if ctx.euid == 0 { crate::notify::invoking_uid(std::env::var("SUDO_UID").ok().as_deref()) } else { None };
        if ctx.euid != 0 || uid.is_some() {
            let (s, b) = crate::notify::message(&wf.name, ok, secs);
            crate::notify::send(&ctx.exec, uid, &s, &b);
        }
    }
}

/// Runs queued dashboard actions in order, honoring `behavior.stop_on_failure`.
pub fn run_items(ctx: &Ctx, items: &[ui::menu::MenuItem], p: &mut dyn Prompter, bin: BinpkgMode) {
    for &it in items {
        println!("\n══ {} ══", it.label());
        match run_menu_item(ctx, it, p, bin) {
            Ok(0) => {}
            Ok(c) => {
                println!("\n{} finished with exit code {c}.", it.label());
                if ctx.cfg.behavior.stop_on_failure {
                    println!("Remaining queued actions skipped (behavior.stop_on_failure).");
                    break;
                }
            }
            Err(e) => {
                eprintln!("port: {e:#}");
                if ctx.cfg.behavior.stop_on_failure {
                    break;
                }
            }
        }
    }
}

/// From the dashboard (not root): run the queue as root via sudo/doas, then come back.
pub fn elevate_queue(ctx: &Ctx, items: &[ui::menu::MenuItem], bin: BinpkgMode) -> Option<i32> {
    elevate_queue_with(ctx, items, bin, &|n| crate::elevate::find_in_system_dirs(n), &crate::elevate::is_root_trusted)
}

pub fn elevate_queue_with(
    ctx: &Ctx,
    items: &[ui::menu::MenuItem],
    bin: BinpkgMode,
    find: &dyn Fn(&str) -> Option<std::path::PathBuf>,
    trusted: &dyn Fn(&std::path::Path) -> bool,
) -> Option<i32> {
    let exe = std::env::current_exe().unwrap_or_default();
    let plan = match crate::elevate::plan(ctx.euid, ctx.cfg.behavior.elevation, &exe, items, bin, find, trusted) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("port: {e}");
            return None;
        }
    };
    println!("\nThese actions need root. Running them through {} (you will be asked for your password by {} itself):", plan.program.display(), plan.program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    match crate::elevate::run(&ctx.exec, &plan) {
        Ok(c) => {
            if c != 0 {
                println!("\nThe elevated run ended with exit code {c} (a wrong password, a refusal by sudo, or a failed action; see above).");
            }
            Some(c)
        }
        Err(e) => {
            eprintln!("port: could not start {}: {e}", plan.program.display());
            None
        }
    }
}
