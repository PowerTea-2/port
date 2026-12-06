//! Running workflows: the real step runner, the retry loop (autounmask, diagnosis, recovery),
//! the change journal helpers and what happens after a run.
use super::*;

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
            let dir = default_session_dir();
            if ctx.cfg.output.keep_session_logs > 0 {
                // room for the log about to be created
                crate::runner::logging::prune_session_logs(&dir, ctx.cfg.output.keep_session_logs - 1);
            }
            SessionLog::create(&dir, label, ctx.cfg.output.timestamps).ok()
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

pub(crate) fn outcome_from(code: i32, declined: bool) -> StepOutcome {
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
        crate::resolver::selection::confirm(&mut self.prompter, &format!("{prompt} [y/N] ")).unwrap_or(false)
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
            // one live status line on a terminal: which repository is syncing, eix progress
            let live = std::io::stdout().is_terminal();
            let mut shown = String::new();
            let mut status = |line: &str| {
                if !live {
                    return;
                }
                if let Some(s) = live_status(line) {
                    if s != shown {
                        use std::io::Write;
                        print!("\r\x1b[2K  … {s}");
                        let _ = std::io::stdout().flush();
                        shown = s;
                    }
                }
            };
            let res = crate::runner::pty::run_headless_watch(&self.ctx.exec, &step.program, &step.arguments, &step.env, self.log.as_mut(), &mut status);
            if live && !shown.is_empty() {
                print!("\r\x1b[2K");
            }
            return match res {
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

pub(crate) fn update_tools(ctx: &Ctx) -> update::Tools {
    update::Tools {
        emaint: ctx.exec.which("emaint").is_some(),
        eix_by_sync_hook: ctx.exec.which("eix-update").is_some() && crate::backend::eix::sync_hook_runs_eix(&ctx.cfg.paths.etc_dir.join("portage")),
    }
}

/// The change journals a run may write to: this process's, and root's (an elevated run from the
/// dashboard writes /var/lib/port while the dashboard runs as the user). Deduplicated.
#[cfg_attr(not(feature = "tui"), allow(dead_code))] // used by the dashboard
pub(crate) fn change_journals(ctx: &Ctx) -> Vec<std::path::PathBuf> {
    let mut v = vec![change_journal(ctx)];
    let sys = config_journal::path_in(std::path::Path::new(crate::runner::logging::SYSTEM_STATE_DIR));
    if !v.contains(&sys) {
        v.push(sys);
    }
    v
}

/// Event counts per journal, to compare after a run.
#[cfg_attr(not(feature = "tui"), allow(dead_code))] // used by the dashboard
pub(crate) fn journal_marks(paths: &[std::path::PathBuf]) -> Vec<usize> {
    paths.iter().map(|p| config_journal::read_events(p).len()).collect()
}

/// One line about entries added or removed under /etc/portage since `marks` (for the dashboard).
#[cfg_attr(not(feature = "tui"), allow(dead_code))] // used by the dashboard
pub(crate) fn config_changes_since(paths: &[std::path::PathBuf], marks: &[usize]) -> Option<String> {
    let mut added: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    for (p, m) in paths.iter().zip(marks) {
        for e in config_journal::read_events(p).into_iter().skip(*m) {
            match e.event.as_str() {
                "added" => added.push(format!("#{} {}", e.id, if e.kind.is_empty() { "entry".to_string() } else { e.kind.clone() })),
                "removed" => removed.push(format!("#{}", e.id)),
                _ => {}
            }
        }
    }
    if added.is_empty() && removed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(format!("added {}", added.join(", ")));
    }
    if !removed.is_empty() {
        parts.push(format!("removed {}", removed.join(", ")));
    }
    Some(format!("/etc/portage changed: {} · details: port autounmask list", parts.join("; ")))
}

/// The live status for one output line of a quiet step, if the line says what is happening.
pub(crate) fn live_status(line: &str) -> Option<String> {
    let l = line.trim();
    if let Some(rest) = l.strip_prefix(">>> Syncing repository '") {
        return rest.split('\'').next().map(|r| format!("syncing {r}"));
    }
    if let Some(rest) = l.strip_prefix("Action: sync for repo: ") {
        return rest.split(',').next().map(|r| format!("{} synced", r.trim()));
    }
    if let Some(rest) = l.strip_prefix("Reading category") {
        // "Reading category  92|189 ( 48): gui-desq..."
        let counts = rest.split_whitespace().next()?;
        let (n, total) = counts.split_once('|')?;
        return Some(format!("eix: reading category {n} of {total}"));
    }
    if l.starts_with("Writing database file") {
        return Some("eix: writing the index".into());
    }
    if l.starts_with("Applying masks") || l.starts_with("Calculating hash tables") {
        return Some("eix: finishing".into());
    }
    None
}

/// Short, plain-language summary of a `RunMode::Summarized` step's output.
pub(crate) fn summarize_step(program: &str, lines: &[String]) -> Vec<String> {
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
    let state_dir = ctx.cfg.paths.state_dir_or_default();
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
    Ok(crate::resolver::selection::confirm(p, q)?)
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Journal of every line port writes under /etc/portage.
pub fn change_journal(ctx: &Ctx) -> std::path::PathBuf {
    config_journal::path_in(&ctx.cfg.paths.state_dir_or_default())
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

pub(crate) fn journal_event(ctx: &Ctx, id: u64, event: &str, f: impl FnOnce(&mut config_journal::Event)) {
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
pub(crate) fn finish_entries(ctx: &Ctx, added: &[(u64, Mode)], code: i32, p: &mut dyn Prompter) -> Result<()> {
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
pub(crate) fn command_line(step: &CommandStep) -> String {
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

pub(crate) fn tuning_path(ctx: &Ctx) -> std::path::PathBuf {
    let dir = ctx.cfg.paths.state_dir_or_default();
    crate::tune::jsonl_path(&dir)
}

/// Housekeeping after a real run: count merged packages (milestones) and notify after long runs.
pub(crate) fn after_run(ctx: &Ctx, wf: &Workflow, ok: bool, secs: u64, log_offset: u64) {
    let state = ctx.cfg.paths.state_dir_or_default();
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

#[cfg(test)]
mod tests {
    use super::{config_changes_since, journal_marks, live_status};
    use crate::workflow::config_journal::{append, path_in, Event};

    #[test]
    fn dashboard_notice_lists_changes_made_during_the_run() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let paths = vec![path_in(a.path()), path_in(b.path())];
        let ev = |id: u64, event: &str, kind: &str| Event { id, event: event.into(), kind: kind.into(), ..Default::default() };
        append(&paths[0], &[ev(1, "added", "keyword")]).unwrap();
        let marks = journal_marks(&paths);
        assert_eq!(config_changes_since(&paths, &marks), None, "nothing new yet");
        append(&paths[1], &[ev(7, "added", "use"), ev(8, "added", "patch")]).unwrap();
        append(&paths[0], &[ev(1, "removed", "")]).unwrap();
        let n = config_changes_since(&paths, &marks).unwrap();
        assert_eq!(n, "/etc/portage changed: added #7 use, #8 patch; removed #1 · details: port autounmask list");
    }

    #[test]
    fn live_status_lines() {
        assert_eq!(live_status(">>> Syncing repository 'guru' into '/var/db/repos/guru'...").as_deref(), Some("syncing guru"));
        assert_eq!(live_status("Action: sync for repo: gentoo, returned code = 0").as_deref(), Some("gentoo synced"));
        assert_eq!(live_status("     Reading category  92|189 ( 48): gui-desq...").as_deref(), Some("eix: reading category 92 of 189"));
        assert_eq!(live_status("Writing database file /var/cache/eix/portage.eix...").as_deref(), Some("eix: writing the index"));
        assert_eq!(live_status(" * ERROR: gui-wm/newm-9999::wayland-desktop failed (depend phase):"), None);
    }
}
