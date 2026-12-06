//! `port check`: read-only health checks.
use crate::backend::eix::{index_state, stale_hint, IndexState};
use crate::backend::optional::TOOLS;
use crate::config::Config;
use crate::runner::executor::Executor;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
    Info,
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub level: Level,
    pub name: String,
    pub detail: String,
}

fn f(level: Level, name: &str, detail: impl Into<String>) -> Finding {
    Finding { level, name: name.into(), detail: detail.into() }
}

/// Finds Portage's pending config updates (._cfgNNNN_ files). Depth-limited.
pub fn pending_config_updates(root: &Path, max_depth: usize) -> Vec<std::path::PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth > 0 {
                    walk(&p, depth - 1, out);
                }
            } else if e.file_name().to_string_lossy().starts_with("._cfg") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, max_depth, &mut out);
    out.sort();
    out
}

pub fn run(cfg: &Config, exec: &Executor, euid: u32, full: bool) -> Vec<Finding> {
    let mut v = Vec::new();
    // Slow checks run in parallel through the scheduler (all read-only): `emaint --check all`
    // (root only), and news/advisories through the input-keyed cache (nothing runs when unchanged).
    let state = cfg.paths.state_dir_or_default();
    let timeout = std::time::Duration::from_secs(cfg.preflight.timeout_secs);
    enum Slow {
        Emaint(Option<std::io::Result<crate::runner::executor::Captured>>),
        Facts(Vec<crate::preflight::Fact>),
    }
    let do_emaint = euid == 0 && exec.which("emaint").is_some();
    let mut slow = crate::scheduler::run_all(vec![
        crate::scheduler::Job::new("emaint --check all", crate::scheduler::Class::ReadOnly, || {
            Slow::Emaint(do_emaint.then(|| exec.capture("emaint", &crate::backend::emaint::check_all())))
        }),
        crate::scheduler::Job::new("preflight", crate::scheduler::Class::ReadOnly, || {
            use crate::preflight::Task;
            Slow::Facts(crate::preflight::run_cached(&[Task::News, Task::DiskSpace, Task::Glsa], cfg, exec, timeout, &state))
        }),
    ])
    .into_iter();
    let (Some(Slow::Emaint(emaint)), Some(Slow::Facts(facts))) = (slow.next(), slow.next()) else { unreachable!("two jobs, in order") };
    // Portage version and profile from the filesystem (no Python start-up).
    match portage_version(&cfg.paths.vdb) {
        Some(ver) => {
            let profile = std::fs::read_link(cfg.paths.etc_dir.join("portage/make.profile"))
                .ok()
                .map(|p| p.display().to_string())
                .and_then(|p| p.split_once("/profiles/").map(|(_, r)| r.to_string()).or(Some(p)))
                .unwrap_or_else(|| "profile unknown".into());
            v.push(f(Level::Ok, "Portage", format!("Portage {ver} ({profile})")));
        }
        None if exec.which("emerge").is_none() => v.push(f(Level::Fail, "Portage", "emerge not found in PATH")),
        None => v.push(f(Level::Fail, "Portage", "sys-apps/portage is not recorded as installed")),
    }
    match crate::workflow::update::sync_age(cfg) {
        Some(a) if a > 7 * 86_400 => v.push(f(Level::Warn, "Sync", format!("repositories synced {}: run `sudo port sync`", crate::backend::emergelog::age_words(a)))),
        Some(a) => v.push(f(Level::Ok, "Sync", format!("repositories synced {}", crate::backend::emergelog::age_words(a)))),
        None => v.push(f(Level::Info, "Sync", "last sync unknown (none recorded in emerge.log, or it is not readable)")),
    }
    if exec.which("eix").is_some() {
        match index_state(&cfg.paths.eix_cache, &cfg.paths.repos_dir) {
            IndexState::Fresh => v.push(f(Level::Ok, "eix index", "up to date")),
            s => v.push(f(Level::Warn, "eix index", stale_hint(&s).unwrap_or_default())),
        }
    } else {
        v.push(f(Level::Info, "eix", "not installed — fuzzy package resolution unavailable (app-portage/eix)"));
    }
    let level_of = |s: &crate::preflight::State| match s {
        crate::preflight::State::Clean => Level::Ok,
        crate::preflight::State::Attention => Level::Warn,
        crate::preflight::State::Unavailable => Level::Info,
    };
    for fct in facts.iter().filter(|x| x.task == crate::preflight::Task::News) {
        v.push(f(level_of(&fct.state), fct.task.name(), fct.detail.clone()));
    }
    let cfgs = pending_config_updates(&cfg.paths.etc_dir, 6);
    if cfgs.is_empty() {
        v.push(f(Level::Ok, "Config updates", "none pending"));
    } else {
        v.push(f(Level::Warn, "Config updates", format!("{} pending (e.g. {}) — run: etc-update or dispatch-conf", cfgs.len(), cfgs[0].display())));
    }
    match std::fs::read_to_string(&cfg.paths.preserved_libs_registry) {
        Ok(t) if t.trim().len() > 2 && t.trim() != "{}" => {
            v.push(f(Level::Warn, "Preserved libraries", "registry is not empty — run: sudo port update (or emerge @preserved-rebuild)"))
        }
        _ => v.push(f(Level::Ok, "Preserved libraries", "none recorded")),
    }
    match emaint {
        Some(Ok(r)) if r.outcome.success() => v.push(f(Level::Ok, "Package database", "emaint --check all passed")),
        Some(Ok(r)) => v.push(f(Level::Fail, "Package database", format!("emaint reported problems (exit {})", r.outcome.code()))),
        Some(Err(e)) => v.push(f(Level::Fail, "Package database", e.to_string())),
        None if euid != 0 => v.push(f(Level::Info, "Package database", "emaint check needs root: sudo port check")),
        None => {}
    }
    for fct in facts.iter().filter(|x| x.task != crate::preflight::Task::News) {
        v.push(f(level_of(&fct.state), fct.task.name(), fct.detail.clone()));
    }
    // Read-only external diagnostics. Exit status only; their output is not parsed.
    let long = std::time::Duration::from_secs(60);
    if !full {
        v.push(f(Level::Info, "Linkage", "not scanned (slow): use `port check --full` for revdep-rebuild --pretend"));
        v.push(f(Level::Info, "Obsolete entries", "not scanned (slow): use `port check --full` for eix-test-obsolete"));
    } else if exec.which("revdep-rebuild").is_some() {
        match exec.capture_timeout("revdep-rebuild", &["--pretend".into()], long) {
            Ok(r) if r.outcome.success() => v.push(f(Level::Ok, "Linkage", "revdep-rebuild --pretend found nothing to rebuild")),
            Ok(r) => v.push(f(Level::Warn, "Linkage", format!("revdep-rebuild --pretend exited {}: run it yourself to see the list", r.outcome.code()))),
            Err(e) => v.push(f(Level::Info, "Linkage", format!("unavailable: {e}"))),
        }
    } else {
        v.push(f(Level::Info, "Linkage", "revdep-rebuild not installed (app-portage/gentoolkit)"));
    }
    if !full {
        // skipped above
    } else if exec.which("eix-test-obsolete").is_some() {
        match exec.capture_timeout("eix-test-obsolete", &[], long) {
            Ok(r) if r.outcome.success() && r.stdout.trim().is_empty() => v.push(f(Level::Ok, "Obsolete entries", "none reported by eix-test-obsolete")),
            Ok(_) => v.push(f(Level::Info, "Obsolete entries", "eix-test-obsolete printed output: review it yourself")),
            Err(e) => v.push(f(Level::Info, "Obsolete entries", format!("unavailable: {e}"))),
        }
    } else {
        v.push(f(Level::Info, "Obsolete entries", "eix-test-obsolete not installed (app-portage/eix)"));
    }
    let mut missing = Vec::new();
    for t in TOOLS {
        if exec.which(t.program).is_none() {
            missing.push(format!("{} ({})", t.program, t.package));
        }
    }
    if missing.is_empty() {
        v.push(f(Level::Ok, "Optional tools", "all detected"));
    } else {
        v.push(f(Level::Info, "Optional tools", format!("missing: {}", missing.join(", "))));
    }
    v
}

/// Installed Portage version from the vdb (`sys-apps/portage-3.0.83` → `3.0.83`), newest if several.
pub fn portage_version(vdb: &std::path::Path) -> Option<String> {
    let mut v: Vec<String> = std::fs::read_dir(vdb.join("sys-apps"))
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().strip_prefix("portage-").filter(|r| r.starts_with(|c: char| c.is_ascii_digit())).map(String::from))
        .collect();
    v.sort();
    v.pop()
}

pub fn render(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|x| {
            let m = match x.level {
                Level::Ok => "✓",
                Level::Warn => "!",
                Level::Fail => "✗",
                Level::Info => "·",
            };
            format!("  {m} {:<20} {}", x.name, x.detail)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn exit_code(findings: &[Finding]) -> i32 {
    // Issues of any kind -> 1; clean -> 0. (2 is reserved for usage errors.)
    if findings.iter().any(|x| matches!(x.level, Level::Fail | Level::Warn)) {
        crate::exitcode::GENERIC
    } else {
        crate::exitcode::OK
    }
}
