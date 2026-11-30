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
    match exec.which("emerge") {
        Some(_) => match exec.capture("emerge", &["--version".into()]) {
            Ok(r) if r.outcome.success() => v.push(f(Level::Ok, "Portage", r.stdout.trim())),
            _ => v.push(f(Level::Fail, "Portage", "emerge --version failed")),
        },
        None => v.push(f(Level::Fail, "Portage", "emerge not found in PATH")),
    }
    if exec.which("eix").is_some() {
        match index_state(&cfg.paths.eix_cache, &cfg.paths.repos_dir) {
            IndexState::Fresh => v.push(f(Level::Ok, "eix index", "up to date")),
            s => v.push(f(Level::Warn, "eix index", stale_hint(&s).unwrap_or_default())),
        }
    } else {
        v.push(f(Level::Info, "eix", "not installed — fuzzy package resolution unavailable (app-portage/eix)"));
    }
    if exec.which("eselect").is_some() {
        match exec.capture("eselect", &["news".into(), "count".into(), "new".into()]) {
            Ok(r) if r.outcome.success() => {
                let n = r.stdout.trim();
                if n == "0" || n.is_empty() {
                    v.push(f(Level::Ok, "Gentoo news", "no unread items"));
                } else {
                    v.push(f(Level::Warn, "Gentoo news", format!("{n} unread — run: eselect news read")));
                }
            }
            _ => v.push(f(Level::Info, "Gentoo news", "could not query eselect news")),
        }
    } else {
        v.push(f(Level::Info, "Gentoo news", "eselect not installed"));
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
    if euid == 0 && exec.which("emaint").is_some() {
        match exec.capture("emaint", &crate::backend::emaint::check_all()) {
            Ok(r) if r.outcome.success() => v.push(f(Level::Ok, "Package database", "emaint --check all passed")),
            Ok(r) => v.push(f(Level::Fail, "Package database", format!("emaint reported problems (exit {})", r.outcome.code()))),
            Err(e) => v.push(f(Level::Fail, "Package database", e.to_string())),
        }
    } else if euid != 0 {
        v.push(f(Level::Info, "Package database", "emaint check needs root: sudo port check"));
    }
    // Additional preflight checks (disk space, advisories), bounded by the configured timeout.
    let timeout = std::time::Duration::from_secs(cfg.preflight.timeout_secs);
    for fct in crate::preflight::run_tasks(&[crate::preflight::Task::DiskSpace, crate::preflight::Task::Glsa], cfg, exec, timeout) {
        let level = match fct.state {
            crate::preflight::State::Clean => Level::Ok,
            crate::preflight::State::Attention => Level::Warn,
            crate::preflight::State::Unavailable => Level::Info,
        };
        v.push(f(level, fct.task.name(), fct.detail));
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
