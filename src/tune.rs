//! `port tune`: advisory estimates for MAKEOPTS / --jobs / --load-average / niceness.
//! Hard rules: never edits any file except its own opt-in telemetry JSONL; no daemon (the sampler
//! thread exists only while an emerge that `port` launched runs); numbers are estimates and are
//! withheld until `MIN_RUNS` recorded runs exist. Only minima/peaks are stored, never time series.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Below this many recorded runs `advise` returns `NotEnoughData` and no numbers.
pub const MIN_RUNS: usize = 5;
/// Confidence labels by run count.
pub fn confidence(runs: usize) -> &'static str {
    match runs {
        0..=9 => "low",
        10..=24 => "medium",
        _ => "high",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Fast,
    #[default]
    Balanced,
    Quiet,
}

impl Profile {
    pub fn name(self) -> &'static str {
        match self {
            Profile::Fast => "fast",
            Profile::Balanced => "balanced",
            Profile::Quiet => "quiet",
        }
    }
    /// Documented RAM-per-job range (GiB): fast uses the low end, quiet the high end.
    pub fn gib_per_job(self) -> f64 {
        match self {
            Profile::Fast => 1.0,
            Profile::Balanced => 1.5,
            Profile::Quiet => 2.0,
        }
    }
    pub fn niceness(self) -> Option<u32> {
        (self == Profile::Quiet).then_some(19)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Peaks {
    pub samples: u64,
    pub min_mem_avail_kb: Option<u64>,
    pub max_swap_used_kb: Option<u64>,
    pub max_load1: Option<f64>,
    /// PSI `some avg10` peaks (percent); None when the kernel has no /proc/pressure.
    pub max_psi_mem: Option<f64>,
    pub max_psi_cpu: Option<f64>,
    pub max_psi_io: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub ts: u64,
    pub exit: i32,
    pub secs: u64,
    pub makeopts: String,
    pub jobs: Option<u32>,
    pub load_limit: Option<f64>,
    pub niceness: Option<i32>,
    pub cpus: u32,
    pub ram_kb: u64,
    pub swap_kb: u64,
    pub peaks: Peaks,
    pub packages: Vec<String>,
    /// Non-definitive: a compiler was "Killed" (often the OOM killer).
    pub oom_hint: bool,
    /// Which /proc sources were missing, for honest output.
    pub notes: Vec<String>,
}

/* ---------- /proc readers (root is injectable for tests) ---------- */

#[derive(Debug, Clone, Default)]
pub struct Reading {
    pub load1: Option<f64>,
    pub mem_total_kb: Option<u64>,
    pub mem_avail_kb: Option<u64>,
    pub swap_total_kb: Option<u64>,
    pub swap_free_kb: Option<u64>,
    pub psi_mem: Option<f64>,
    pub psi_cpu: Option<f64>,
    pub psi_io: Option<f64>,
}

fn meminfo(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.split_whitespace().next()?.parse().ok())
}

/// `some avg10=1.23 avg60=...` -> 1.23
fn psi_some_avg10(text: &str) -> Option<f64> {
    text.lines().find(|l| l.starts_with("some "))?.split_whitespace().find_map(|t| t.strip_prefix("avg10=")?.parse().ok())
}

pub fn read_proc(root: &Path) -> (Reading, Vec<String>) {
    let mut r = Reading::default();
    let mut notes = Vec::new();
    match std::fs::read_to_string(root.join("loadavg")) {
        Ok(t) => r.load1 = t.split_whitespace().next().and_then(|v| v.parse().ok()),
        Err(_) => notes.push("/proc/loadavg unavailable".into()),
    }
    match std::fs::read_to_string(root.join("meminfo")) {
        Ok(t) => {
            r.mem_total_kb = meminfo(&t, "MemTotal");
            r.mem_avail_kb = meminfo(&t, "MemAvailable");
            r.swap_total_kb = meminfo(&t, "SwapTotal");
            r.swap_free_kb = meminfo(&t, "SwapFree");
        }
        Err(_) => notes.push("/proc/meminfo unavailable".into()),
    }
    for (name, slot) in [("cpu", &mut r.psi_cpu), ("memory", &mut r.psi_mem), ("io", &mut r.psi_io)] {
        match std::fs::read_to_string(root.join("pressure").join(name)) {
            Ok(t) => *slot = psi_some_avg10(&t),
            Err(_) => {
                let n = "/proc/pressure unavailable (kernel without PSI)".to_string();
                if !notes.contains(&n) {
                    notes.push(n);
                }
            }
        }
    }
    (r, notes)
}

impl Peaks {
    pub fn update(&mut self, r: &Reading) {
        self.samples += 1;
        let minf = |cur: Option<u64>, v: Option<u64>| match (cur, v) { (Some(a), Some(b)) => Some(a.min(b)), (a, b) => a.or(b) };
        let maxf = |cur: Option<f64>, v: Option<f64>| match (cur, v) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) };
        self.min_mem_avail_kb = minf(self.min_mem_avail_kb, r.mem_avail_kb);
        let swap_used = r.swap_total_kb.zip(r.swap_free_kb).map(|(t, f)| t.saturating_sub(f));
        self.max_swap_used_kb = match (self.max_swap_used_kb, swap_used) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) };
        self.max_load1 = maxf(self.max_load1, r.load1);
        self.max_psi_mem = maxf(self.max_psi_mem, r.psi_mem);
        self.max_psi_cpu = maxf(self.max_psi_cpu, r.psi_cpu);
        self.max_psi_io = maxf(self.max_psi_io, r.psi_io);
    }
}

/// 1 s for the first 60 s (short linker OOM spikes), then 3 s.
pub fn interval_for(elapsed: Duration) -> Duration {
    if elapsed < Duration::from_secs(60) { Duration::from_secs(1) } else { Duration::from_secs(3) }
}

/// Sampler thread: lives only until `stop()`; returns the peaks and missing-source notes.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<(Peaks, Vec<String>)>>,
}

impl Sampler {
    pub fn start(proc_root: PathBuf) -> Sampler {
        Self::start_with(proc_root, interval_for)
    }

    pub fn start_with(proc_root: PathBuf, interval: fn(Duration) -> Duration) -> Sampler {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let (mut peaks, mut notes) = (Peaks::default(), Vec::new());
            let t0 = Instant::now();
            loop {
                let (r, n) = read_proc(&proc_root);
                peaks.update(&r);
                for x in n {
                    if !notes.contains(&x) {
                        notes.push(x);
                    }
                }
                let wait = interval(t0.elapsed());
                let until = Instant::now() + wait;
                while Instant::now() < until {
                    if flag.load(Ordering::SeqCst) {
                        return (peaks, notes);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                if flag.load(Ordering::SeqCst) {
                    return (peaks, notes);
                }
            }
        });
        Sampler { stop, handle: Some(handle) }
    }

    pub fn stop(mut self) -> (Peaks, Vec<String>) {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.take().and_then(|h| h.join().ok()).unwrap_or_default()
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/* ---------- active settings and run bookkeeping ---------- */

pub fn parse_jobs(opts: &str) -> (Option<u32>, Option<f64>) {
    let t: Vec<&str> = opts.split_whitespace().collect();
    let (mut j, mut l) = (None, None);
    let mut i = 0;
    while i < t.len() {
        let a = t[i];
        if let Some(v) = a.strip_prefix("--jobs=").or_else(|| a.strip_prefix("-j").filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))) {
            j = v.parse().ok();
        } else if (a == "--jobs" || a == "-j") && i + 1 < t.len() {
            j = t[i + 1].parse().ok();
            i += 1;
        } else if let Some(v) = a.strip_prefix("--load-average=").or_else(|| a.strip_prefix("-l").filter(|v| !v.is_empty() && v.chars().next().is_some_and(|c| c.is_ascii_digit()))) {
            l = v.parse().ok();
        } else if (a == "--load-average" || a == "-l") && i + 1 < t.len() {
            l = t[i + 1].parse().ok();
            i += 1;
        }
        i += 1;
    }
    (j, l)
}

/// Package atoms merged between `start` and `end` according to emerge.log lines such as
/// `1700000000:  >>> emerge (1 of 3) media-libs/mesa-24.1.0 to /`.
pub fn packages_from_emerge_log(text: &str, start: u64, end: u64) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in text.lines() {
        let Some((ts, rest)) = l.split_once(':') else { continue };
        let Ok(ts) = ts.trim().parse::<u64>() else { continue };
        if ts < start || ts > end {
            continue;
        }
        let rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix(">>> emerge (") {
            if let Some(pkg) = r.split_once(") ").and_then(|(_, p)| p.split_whitespace().next()) {
                let pkg = pkg.to_string();
                if !out.contains(&pkg) {
                    out.push(pkg);
                }
            }
        }
    }
    out
}

pub fn looks_like_oom(lines: &[String]) -> bool {
    lines.iter().any(|l| l.contains("Killed signal terminated") || l.contains("signal terminated program"))
}

pub fn jsonl_path(state_dir: &Path) -> PathBuf {
    state_dir.join("tuning.jsonl")
}

/// One `write_all` per record (same atomic-append rule as history).
pub fn append_run(path: &Path, r: &RunRecord) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut line = serde_json::to_string(r).map_err(|e| std::io::Error::other(e.to_string()))?;
    line.push('\n');
    crate::runner::permissions::open_append(path)?.write_all(line.as_bytes())
}

pub fn load_runs(path: &Path) -> Vec<RunRecord> {
    std::fs::read_to_string(path).map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

/* ---------- the advisor ---------- */

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Advice {
    NotEnoughData { have: usize, need: usize },
    Suggestion(Suggestion),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub runs: usize,
    pub confidence: &'static str,
    pub profile: Profile,
    pub current: String,
    pub observed: Vec<String>,
    pub makeopts: String,
    pub emerge_jobs: u32,
    pub niceness: Option<u32>,
    pub reason: String,
    pub heavy: Vec<String>,
    pub notes: Vec<String>,
}

const HEAVY: [&str; 12] = [
    "dev-lang/rust", "dev-lang/rust-bin", "sys-devel/llvm", "llvm-core/llvm", "llvm-core/clang", "sys-devel/clang", "www-client/firefox", "www-client/chromium", "dev-qt/qtwebengine", "app-office/libreoffice", "sys-devel/gcc", "dev-qt/qtwebkit",
];

fn memory_bound(r: &RunRecord) -> bool {
    let low_ram = r.ram_kb > 0 && r.peaks.min_mem_avail_kb.is_some_and(|m| (m as f64) < 0.10 * r.ram_kb as f64);
    let swapped = r.peaks.max_swap_used_kb.is_some_and(|s| s > 0);
    let psi = r.peaks.max_psi_mem.is_some_and(|p| p >= 10.0);
    low_ram || swapped || psi || r.oom_hint
}

fn cpu_underused(r: &RunRecord) -> bool {
    let load_low = r.peaks.max_load1.is_some_and(|l| r.cpus > 0 && l < 0.7 * r.cpus as f64);
    let psi_cpu_low = r.peaks.max_psi_cpu.is_none_or(|p| p < 5.0);
    load_low && psi_cpu_low && !memory_bound(r) && r.peaks.max_psi_io.is_none_or(|p| p < 5.0)
}

pub fn advise(runs: &[RunRecord], profile: Profile) -> Advice {
    let (true, Some(last)) = (runs.len() >= MIN_RUNS, runs.last()) else {
        return Advice::NotEnoughData { have: runs.len(), need: MIN_RUNS };
    };
    let cpus = last.cpus.max(1);
    let ram_gib = last.ram_kb as f64 / 1024.0 / 1024.0;
    let cap = ((ram_gib / profile.gib_per_job()).floor() as u32).clamp(1, cpus);
    let cur_jobs = last.jobs.unwrap_or(cpus);
    let mem_runs = runs.iter().filter(|r| memory_bound(r)).count();
    let idle_runs = runs.iter().filter(|r| cpu_underused(r)).count();
    let (target, reason) = if mem_runs > 0 {
        (cur_jobs.min(cap).saturating_sub(if cur_jobs <= cap { 1 } else { 0 }).max(1), format!("memory pressure, not CPU, was the limit in {mem_runs} of {} runs", runs.len()))
    } else if idle_runs == runs.len() {
        (((cur_jobs as f64 * 1.25).ceil() as u32).min(cap).max(cur_jobs), "CPU stayed under-used with no memory or IO pressure in every run".to_string())
    } else {
        (cur_jobs.min(cap), "no consistent limit observed; capped by cores and RAM per job".to_string())
    };
    let mut observed = Vec::new();
    if let Some(m) = runs.iter().filter_map(|r| r.peaks.min_mem_avail_kb).min() {
        observed.push(format!("min available RAM {:.1} GB", m as f64 / 1024.0 / 1024.0));
    }
    let swap_runs = runs.iter().filter(|r| r.peaks.max_swap_used_kb.is_some_and(|s| s > 0)).count();
    if swap_runs > 0 {
        observed.push(format!("swap used in {swap_runs} runs"));
    }
    if runs.iter().any(|r| r.peaks.max_psi_mem.is_some_and(|p| p >= 10.0)) {
        observed.push("memory pressure high".into());
    }
    if runs.iter().any(|r| r.oom_hint) {
        observed.push("a compiler was killed in some run (possible OOM; not definitive)".into());
    }
    let mut heavy: Vec<String> = Vec::new();
    for r in runs {
        for p in &r.packages {
            for h in HEAVY {
                if (p.starts_with(&format!("{h}-")) || p == h) && !heavy.contains(&h.to_string()) {
                    heavy.push(h.to_string());
                }
            }
        }
    }
    let mut notes: Vec<String> = Vec::new();
    for r in runs {
        for n in &r.notes {
            if !notes.contains(n) {
                notes.push(n.clone());
            }
        }
    }
    if runs.iter().any(|r| r.jobs.is_some_and(|j| j > 1)) {
        notes.push("with --jobs > 1 builds overlap: telemetry is attributed to the whole run, not to single packages".into());
    }
    Advice::Suggestion(Suggestion {
        runs: runs.len(),
        confidence: confidence(runs.len()),
        profile,
        current: format!("MAKEOPTS={} --jobs={}", if last.makeopts.is_empty() { "(unset)" } else { &last.makeopts }, last.jobs.map_or("(unset)".to_string(), |j| j.to_string())),
        observed,
        makeopts: format!("-j{target} -l{}", target + 1),
        emerge_jobs: if target >= 8 { 2 } else { 1 },
        niceness: profile.niceness(),
        reason,
        heavy,
        notes,
    })
}

pub fn render(a: &Advice) -> String {
    match a {
        Advice::NotEnoughData { have, need } => format!(
            "Not enough data: {have} recorded run(s), at least {need} are needed before port suggests numbers.\nEnable collection with [tuning] collect = true in the port config; runs are recorded when port launches emerge.\n"
        ),
        Advice::Suggestion(s) => {
            let mut o = format!("Based on {} runs ({} confidence; confidence is low below 10 runs). These are estimates, not measurements of an optimum.\n", s.runs, s.confidence);
            o.push_str(&format!("Current: {}\n", s.current));
            if !s.observed.is_empty() {
                o.push_str(&format!("Observed: {}\n", s.observed.join(", ")));
            }
            o.push_str(&format!("Suggestion ({}): MAKEOPTS=\"{}\" --jobs={}{}\n", s.profile.name(), s.makeopts, s.emerge_jobs, s.niceness.map(|n| format!(" PORTAGE_NICENESS={n}")).unwrap_or_default()));
            o.push_str(&format!("Why: {}\n", s.reason));
            if !s.heavy.is_empty() {
                o.push_str(&format!("Heavy packages seen: {} (consider lower jobs for these via a package.env override you write yourself)\n", s.heavy.join(", ")));
            }
            for n in &s.notes {
                o.push_str(&format!("Note: {n}\n"));
            }
            o.push_str("Not applied. Edit make.conf yourself if you agree.\n");
            o
        }
    }
}

pub fn cpu_count() -> u32 {
    // SAFETY: sysconf has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if n > 0 { n as u32 } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(mem_avail_gb: f64, swap: u64, psi_mem: f64, load: f64) -> RunRecord {
        RunRecord {
            cpus: 12,
            ram_kb: 16 * 1024 * 1024,
            jobs: Some(12),
            makeopts: "-j12".into(),
            peaks: Peaks { samples: 100, min_mem_avail_kb: Some((mem_avail_gb * 1024.0 * 1024.0) as u64), max_swap_used_kb: Some(swap), max_psi_mem: Some(psi_mem), max_psi_cpu: Some(1.0), max_psi_io: Some(0.0), max_load1: Some(load) },
            ..Default::default()
        }
    }

    #[test]
    fn insufficient_data_gives_no_numbers() {
        let runs: Vec<_> = (0..MIN_RUNS - 1).map(|_| run(8.0, 0, 0.0, 5.0)).collect();
        let a = advise(&runs, Profile::Balanced);
        assert_eq!(a, Advice::NotEnoughData { have: MIN_RUNS - 1, need: MIN_RUNS });
        let t = render(&a);
        assert!(t.contains("Not enough data") && !t.contains("MAKEOPTS=\""));
    }

    #[test]
    fn memory_bound_history_lowers_jobs_and_says_why() {
        let runs: Vec<_> = (0..14).map(|i| run(0.9, if i < 3 { 500_000 } else { 0 }, 40.0, 11.0)).collect();
        let Advice::Suggestion(s) = advise(&runs, Profile::Balanced) else { panic!() };
        let jobs: u32 = s.makeopts.trim_start_matches("-j").split(' ').next().unwrap().parse().unwrap();
        assert!(jobs <= 10, "{jobs}"); // 16 GiB / 1.5 GiB per job = 10 max
        assert!(s.reason.contains("memory pressure"));
        assert_eq!(s.confidence, "medium");
        let t = render(&Advice::Suggestion(s));
        assert!(t.contains("Based on 14 runs") && t.contains("estimates") && t.contains("Not applied"));
        assert!(t.contains("swap used in 3 runs"));
    }

    #[test]
    fn cpu_bound_idle_history_raises_modestly_within_the_ram_cap() {
        let mut runs: Vec<_> = (0..12).map(|_| run(10.0, 0, 0.0, 4.0)).collect();
        for r in &mut runs {
            r.jobs = Some(6);
            r.ram_kb = 64 * 1024 * 1024;
        }
        let Advice::Suggestion(s) = advise(&runs, Profile::Balanced) else { panic!() };
        assert!(s.makeopts.starts_with("-j8"), "{}", s.makeopts); // ceil(6*1.25) = 8, cap min(42, 12 cpus) = 12
        assert!(s.reason.contains("under-used"));
    }

    #[test]
    fn profiles_differ_and_quiet_sets_niceness() {
        let runs: Vec<_> = (0..6).map(|_| run(0.9, 1, 30.0, 11.0)).collect();
        let (Advice::Suggestion(f), Advice::Suggestion(q)) = (advise(&runs, Profile::Fast), advise(&runs, Profile::Quiet)) else { panic!() };
        assert_ne!(f.makeopts, q.makeopts);
        assert_eq!(q.niceness, Some(19));
        assert_eq!(f.niceness, None);
    }

    #[test]
    fn heavy_packages_and_overlap_are_disclosed() {
        let mut runs: Vec<_> = (0..6).map(|_| run(8.0, 0, 0.0, 9.0)).collect();
        runs[2].packages = vec!["dev-lang/rust-1.80.0".into(), "app-editors/vim-9.1".into()];
        let Advice::Suggestion(s) = advise(&runs, Profile::Balanced) else { panic!() };
        assert_eq!(s.heavy, vec!["dev-lang/rust".to_string()]);
        assert!(s.notes.iter().any(|n| n.contains("overlap")));
    }

    #[test]
    fn proc_parsers_and_graceful_degradation() {
        let d = tempfile::tempdir().unwrap();
        let (r, notes) = read_proc(d.path());
        assert!(r.load1.is_none() && notes.iter().any(|n| n.contains("loadavg")) && notes.iter().any(|n| n.contains("PSI")));
        std::fs::write(d.path().join("loadavg"), "3.50 2.00 1.00 1/100 5\n").unwrap();
        std::fs::write(d.path().join("meminfo"), "MemTotal: 16000000 kB\nMemAvailable: 900000 kB\nSwapTotal: 2000000 kB\nSwapFree: 1500000 kB\n").unwrap();
        std::fs::create_dir(d.path().join("pressure")).unwrap();
        std::fs::write(d.path().join("pressure/memory"), "some avg10=12.50 avg60=3.00 avg300=1.00 total=99\nfull avg10=1.00 avg60=0 avg300=0 total=1\n").unwrap();
        let (r, _) = read_proc(d.path());
        assert_eq!((r.load1, r.mem_avail_kb, r.psi_mem), (Some(3.5), Some(900000), Some(12.5)));
        let mut p = Peaks::default();
        p.update(&r);
        assert_eq!((p.min_mem_avail_kb, p.max_swap_used_kb), (Some(900000), Some(500000)));
    }

    #[test]
    fn makeopts_and_emerge_log_parsing() {
        assert_eq!(parse_jobs("--jobs=2 --load-average=9 -v"), (Some(2), Some(9.0)));
        assert_eq!(parse_jobs("-j4 -l5.5"), (Some(4), Some(5.5)));
        assert_eq!(parse_jobs("--jobs 3"), (Some(3), None));
        let log = "100:  >>> emerge (1 of 2) a/b-1 to /\n150:  >>> emerge (2 of 2) c/d-2 to /\n900:  >>> emerge (1 of 1) x/y-1 to /\n";
        assert_eq!(packages_from_emerge_log(log, 90, 200), vec!["a/b-1".to_string(), "c/d-2".to_string()]);
        assert!(looks_like_oom(&["g++: fatal error: Killed signal terminated program cc1plus".to_string()]));
        assert_eq!(interval_for(Duration::from_secs(10)), Duration::from_secs(1));
        assert_eq!(interval_for(Duration::from_secs(90)), Duration::from_secs(3));
    }
}
