//! Variant builds (Phase 6): build the installed version of a package twice, with two flag sets,
//! as binary packages in separate PKGDIRs, then install the one you pick (and swap later).
//! Portage cannot hold two installs of one version and slot, so the variants live as binpkgs:
//!   build:  emerge --buildpkgonly --oneshot --nodeps =cat/pkg-ver   (PKGDIR=<variants>/<cat>/<pn>/<name>)
//!   pick:   emerge --oneshot --nodeps --usepkgonly =cat/pkg-ver     (same PKGDIR)
//! Flags are appended to the effective CFLAGS/CXXFLAGS (the rebuild override mechanism), USE
//! changes go in the child's environment; nothing under /etc/portage is touched.
use crate::backend::vdb;
use crate::commands::{dry_run, now_secs, run_workflow, select_target, yes, Ctx};
use crate::errors::PortError;
use crate::resolver::selection::Prompter;
use crate::runner::permissions::require_root;
use crate::workflow::rebuild::{self, Mode, Override, Target, Var};
use crate::workflow::{CommandStep, RunMode, Workflow};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const META: &str = "variant.json";
pub const PICKED: &str = "picked";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    pub name: String,
    pub cpv: String,
    /// Appended to CFLAGS and CXXFLAGS.
    pub flags: String,
    /// USE changes in the build environment (e.g. "-X lto").
    #[serde(default)]
    pub use_flags: String,
    pub built_at: u64,
    /// Effective values the build ran with.
    #[serde(default)]
    pub cflags: String,
    #[serde(default)]
    pub cxxflags: String,
}

pub fn pkg_dir(root: &Path, cp: &str) -> PathBuf {
    root.join(cp)
}

pub fn variant_dir(root: &Path, cp: &str, name: &str) -> PathBuf {
    pkg_dir(root, cp).join(name)
}

/// Binary package files in a variant's PKGDIR.
pub fn binpkgs(dir: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.file_name().map_or(false, |n| {
                let n = n.to_string_lossy();
                n.ends_with(".gpkg.tar") || n.ends_with(".tbz2") || n.ends_with(".xpak")
            }) {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(dir, &mut v);
    v.sort();
    v
}

fn dir_bytes(d: &Path) -> u64 {
    binpkgs(d).iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub package: String,
    pub variant: Variant,
    pub bytes: u64,
    pub picked: bool,
}

/// Every built variant under `root`, by package.
pub fn list(root: &Path) -> Vec<Listed> {
    let mut out = Vec::new();
    for cat in std::fs::read_dir(root).into_iter().flatten().flatten() {
        for pkg in std::fs::read_dir(cat.path()).into_iter().flatten().flatten() {
            let cp = format!("{}/{}", cat.file_name().to_string_lossy(), pkg.file_name().to_string_lossy());
            let picked = std::fs::read_to_string(pkg.path().join(PICKED)).ok().map(|s| s.trim().to_string());
            for v in std::fs::read_dir(pkg.path()).into_iter().flatten().flatten().filter(|e| e.path().is_dir()) {
                let Some(meta) = std::fs::read_to_string(v.path().join(META)).ok().and_then(|t| serde_json::from_str::<Variant>(&t).ok()) else { continue };
                out.push(Listed { package: cp.clone(), picked: picked.as_deref() == Some(meta.name.as_str()), bytes: dir_bytes(&v.path()), variant: meta });
            }
        }
    }
    out.sort_by(|a, b| (a.package.as_str(), a.variant.name.as_str()).cmp(&(b.package.as_str(), b.variant.name.as_str())));
    out
}

/// A package with variants, by `cat/pn` or a unique `pn`.
pub fn find_package(root: &Path, query: &str) -> Result<String, PortError> {
    let mut all: Vec<String> = list(root).into_iter().map(|l| l.package).collect();
    all.dedup();
    if all.contains(&query.to_string()) {
        return Ok(query.to_string());
    }
    let hits: Vec<&String> = all.iter().filter(|c| c.rsplit('/').next() == Some(query)).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(PortError::Precondition(format!("no variants of '{query}' (see: port variant list)"))),
        _ => Err(PortError::Selection(format!("'{query}' matches {}; use category/name", hits.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")))),
    }
}

fn variants_root(ctx: &Ctx) -> PathBuf {
    ctx.cfg.paths.variants_dir.clone()
}

fn base_args() -> Vec<String> {
    // Never take a binary from elsewhere; never pull in dependencies (they must be installed).
    ["--oneshot", "--nodeps", "--usepkg=n", "--getbinpkg=n"].iter().map(|s| s.to_string()).collect()
}

/// One variant to build: a name, flag overrides (appended to the effective values), USE changes,
/// and a short human description of the choice.
#[derive(Debug, Clone)]
pub struct Spec {
    pub name: String,
    pub overrides: Vec<Override>,
    pub use_flags: String,
    pub describe: String,
}

impl Spec {
    /// `--a '<flags>'`: appended to CFLAGS and CXXFLAGS.
    pub fn from_flags(name: &str, flags: &str, use_flags: &str) -> Result<Spec, PortError> {
        let mut overrides = Vec::new();
        if !flags.trim().is_empty() {
            for var in [Var::Cflags, Var::Cxxflags] {
                overrides.push(Override { var, mode: Mode::Append, value: rebuild::validate_flags(var, flags)? });
            }
        }
        Ok(Spec { name: name.into(), overrides, use_flags: use_flags.trim().into(), describe: if flags.trim().is_empty() { "(flags unchanged)".into() } else { flags.trim().into() } })
    }
}

/// The build steps (and nothing else).
pub fn build_workflow(ctx: &Ctx, t: &Target, specs: &[(String, Vec<(String, String)>)]) -> Workflow {
    let root = variants_root(ctx);
    let steps = specs
        .iter()
        .map(|(name, env)| {
            let mut args = vec!["--buildpkgonly".to_string()];
            args.extend(base_args());
            if ctx.cfg.output.quiet_build {
                args.push("--quiet-build=y".into());
            }
            args.push(t.atom());
            let mut env = env.clone();
            env.push(("PKGDIR".into(), variant_dir(&root, &t.cat_pn, name).display().to_string()));
            CommandStep::new(&format!("Build variant {name}"), "emerge", args).root().mode(RunMode::Progress).env(env)
        })
        .collect();
    Workflow { name: format!("Variants of {}", t.cpv()), invocation: format!("variant {}", t.cat_pn), steps, stop_on_failure: false }
}

/// Options for what happens after the builds.
#[derive(Debug, Clone, Default)]
pub struct After {
    /// Skip the comparison.
    pub no_bench: bool,
    /// Command to time instead of `<main program> --version`.
    pub bench_cmd: Option<String>,
    pub runs: Option<usize>,
}

/// The interactive flow (`port variant <pkg>` with no flags): for each variant, the same choices as
/// `port rebuild` (optimization, CPU tuning, LTO, extra flags) plus USE changes.
pub fn wizard_specs(ctx: &Ctx, t: &Target, p: &mut dyn Prompter) -> Result<Option<Vec<Spec>>> {
    let tc = crate::backend::portageq::probe(&ctx.exec);
    let mut specs: Vec<Spec> = Vec::new();
    for (i, default) in ["a", "b"].iter().enumerate() {
        p.say(&format!("\n── Variant {} of {} ──", i + 1, t.cpv()));
        let name = p.ask(&format!("Name for this variant [{default}]: "))?.unwrap_or_default();
        let name = if name.trim().is_empty() { default.to_string() } else { name.trim().to_string() };
        if specs.iter().any(|s| s.name == name) {
            return Err(PortError::Selection("the two variants need different names".into()).into());
        }
        let heading = format!("Flags for variant {name} of {} ({}). Choices are appended to the flags it uses now; you confirm both variants together before anything is built.", t.cpv(), tc.name());
        #[cfg(feature = "tui")]
        let picked = if crate::entry::frontend() == crate::entry::Frontend::Tui {
            crate::ui::flags::run_wizard(&crate::commands::load_theme(ctx), &tc, &format!("{} — variant {name}", t.label()))?
        } else {
            rebuild::text_wizard_for(p, &tc, &heading, None)?
        };
        #[cfg(not(feature = "tui"))]
        let picked = rebuild::text_wizard_for(p, &tc, &heading, None)?;
        let Some(c) = picked else { return Ok(None) };
        let overrides = c.overrides(&tc);
        let describe = {
            let mut d: Vec<String> = overrides.iter().filter(|o| o.var == Var::Cflags || o.var == Var::Ldflags || o.var == Var::Rustflags).map(|o| format!("{}+={}", o.var.name(), o.value)).collect();
            if d.is_empty() {
                d.push("(flags unchanged)".into());
            }
            d.join(" ")
        };
        let use_flags = p.ask("USE changes for this variant (e.g. -X lto; Enter for none): ")?.unwrap_or_default();
        let use_flags = use_flags.trim().to_string();
        if !use_flags.split_whitespace().all(|u| u.trim_start_matches(['-', '+']).chars().all(|c| c.is_ascii_alphanumeric() || "_-@.".contains(c))) {
            return Err(PortError::Selection(format!("'{use_flags}' is not a list of USE flags")).into());
        }
        specs.push(Spec { name, overrides, use_flags, describe });
    }
    Ok(Some(specs))
}

/// `port variant <pkg>`: flags given on the command line, or chosen with the wizard when none are.
pub fn cmd_variant(ctx: &Ctx, package: &str, given: Option<Vec<Spec>>, after: &After, p: &mut dyn Prompter) -> Result<i32> {
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let t = select_target(ctx, &installed, package, p)?;
    let specs = match given {
        Some(s) => s,
        None => {
            if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                return Err(PortError::Selection("no flags given and no terminal for the chooser: use --a '<flags>' --b '<flags>'".into()).into());
            }
            match wizard_specs(ctx, &t, p)? {
                Some(s) => s,
                None => {
                    println!("Cancelled; nothing was built.");
                    return Ok(crate::exitcode::CANCELLED);
                }
            }
        }
    };
    let code = build(ctx, &t, &specs, p)?;
    if code != 0 || dry_run() {
        return Ok(code);
    }
    let built: Vec<String> = list(&variants_root(ctx)).into_iter().filter(|l| l.package == t.cat_pn && specs.iter().any(|s| s.name == l.variant.name)).map(|l| l.variant.name).collect();
    if built.len() < 2 || after.no_bench {
        if !built.is_empty() {
            println!("\nInstall one with:  sudo port variant pick {} <{}>", t.cat_pn, built.join("|"));
        }
        return Ok(code);
    }
    compare_and_choose(ctx, &t.cat_pn, after, p)
}

fn build(ctx: &Ctx, t: &Target, specs: &[Spec], p: &mut dyn Prompter) -> Result<i32> {
    let etc_portage = ctx.cfg.paths.etc_dir.join("portage");
    let mut envs: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut metas: Vec<Variant> = Vec::new();
    for sp in specs {
        if !sp.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') || sp.name.is_empty() || sp.name.starts_with('.') {
            return Err(PortError::Selection(format!("variant name '{}': letters, digits, - and _ only", sp.name)).into());
        }
        let eff = rebuild::compute_effective(&sp.overrides, &|v| crate::backend::effective::effective_value(&ctx.exec, &etc_portage, &t.cat_pn, &t.atom(), v, false))?;
        let mut env = rebuild::env_pairs(&eff);
        if !sp.use_flags.is_empty() {
            env.push(("USE".into(), sp.use_flags.clone()));
        }
        let get = |v: Var| eff.iter().find(|e| e.var == v).map(|e| e.value.clone()).unwrap_or_default();
        metas.push(Variant { name: sp.name.clone(), cpv: t.cpv(), flags: sp.describe.clone(), use_flags: sp.use_flags.clone(), built_at: 0, cflags: get(Var::Cflags), cxxflags: get(Var::Cxxflags) });
        envs.push((sp.name.clone(), env));
    }
    let state = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    let hist = crate::backend::emergelog::durations(&ctx.cfg.paths.emerge_log, &state);
    let (cat, pn) = t.cat_pn.split_once('/').unwrap_or(("", &t.cat_pn));
    let size: u64 = vdb::read_var(&vdb::pkg_dir(&ctx.cfg.paths.vdb, cat, pn, &t.version), "SIZE").and_then(|s| s.parse().ok()).unwrap_or(0);
    println!("\nVariants of {} (dependencies must already be installed; nothing is installed now):", t.label());
    for m in &metas {
        println!("  {:<10} {}{}", m.name, m.flags, if m.use_flags.is_empty() { String::new() } else { format!("   USE={}", m.use_flags) });
        if !m.cflags.is_empty() {
            println!("             -> CFLAGS=\"{}\"", m.cflags);
        }
    }
    let e = crate::extras::eta(&hist, std::slice::from_ref(&t.cat_pn));
    if e.known > 0 {
        println!("Time: about {} per build from your history, {} for {}.", crate::extras::hms(e.secs), crate::extras::hms(e.secs * specs.len() as u64), specs.len());
    } else {
        println!("Time: unknown ({} has no recorded build in emerge.log); expect {} full builds.", t.cat_pn, specs.len());
    }
    if size > 0 {
        println!("Disk: up to {} for the binary packages (installed size {} each; binpkgs are compressed), in {}.", crate::workflow::clean_report::human(size * specs.len() as u64), crate::workflow::clean_report::human(size), variants_root(ctx).display());
    }
    if let Some(free) = crate::preflight::free_bytes(&ctx.cfg.paths.portage_tmpdir) {
        if free < crate::preflight::LOW_DISK_BYTES {
            println!("  ! only {} free in {} for building", crate::workflow::clean_report::human(free), ctx.cfg.paths.portage_tmpdir.display());
        }
    }
    let wf = build_workflow(ctx, t, &envs);
    if dry_run() {
        run_workflow(ctx, &wf)?;
        crate::maint::record(ctx, "variant build", &t.cpv(), 0);
        return Ok(0);
    }
    require_root(ctx.euid, "variant", &format!("variant {}", t.cat_pn))?;
    if !yes(p, &format!("Build {} variants of {}? [y/N] ", specs.len(), t.cpv()))? {
        println!("Nothing was built.");
        crate::maint::record(ctx, "variant build", &t.cpv(), crate::exitcode::CANCELLED);
        return Ok(crate::exitcode::CANCELLED);
    }
    let root = variants_root(ctx);
    for (name, _) in &envs {
        // a rebuild of the same variant replaces the old binary
        let d = variant_dir(&root, &t.cat_pn, name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d)?;
    }
    let report = crate::commands::run_workflow_ex(ctx, &wf)?;
    let mut ok = Vec::new();
    for mut m in metas {
        let d = variant_dir(&root, &t.cat_pn, &m.name);
        if !binpkgs(&d).is_empty() {
            m.built_at = now_secs();
            std::fs::write(d.join(META), serde_json::to_string_pretty(&m)?)?;
            ok.push(m.name.clone());
        } else {
            let _ = std::fs::remove_dir_all(&d);
            println!("Variant {} produced no binary package.", m.name);
        }
    }
    if !ok.is_empty() {
        println!("Built: {}.", ok.join(", "));
    }
    crate::maint::record(ctx, "variant build", &format!("{} [{}]", t.cpv(), ok.join(", ")), report.code);
    Ok(report.code)
}

// ---------------------------------------------------------------------------------------------
// Comparison

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Measured {
    pub name: String,
    pub binpkg_bytes: u64,
    pub installed_bytes: u64,
    /// What was timed, with the variant's own program.
    pub command: Option<String>,
    pub runs: usize,
    pub startup_ms_median: Option<f64>,
    pub cpu_ms_mean: Option<f64>,
    pub max_rss_kib: Option<u64>,
    /// Why timing was not possible (no program, it failed, ...).
    pub note: Option<String>,
}

/// Unpacks a binary package (gpkg or tbz2/xpak) into `dest` with tar.
pub fn extract(exec: &crate::runner::executor::Executor, binpkg: &Path, work: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let tar = |args: Vec<String>| -> Result<(), String> {
        let r = exec.capture("tar", &args).map_err(|e| format!("tar: {e}"))?;
        if r.outcome.code() > 1 {
            return Err(format!("tar failed: {}", r.stderr.trim()));
        }
        Ok(())
    };
    let name = binpkg.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name.ends_with(".gpkg.tar") {
        let outer = work.join("gpkg");
        std::fs::create_dir_all(&outer).map_err(|e| e.to_string())?;
        tar(vec!["-xf".into(), binpkg.display().to_string(), "-C".into(), outer.display().to_string()])?;
        let mut image: Option<PathBuf> = None;
        for d in std::fs::read_dir(&outer).into_iter().flatten().flatten() {
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                if f.file_name().to_string_lossy().starts_with("image.tar") {
                    image = Some(f.path());
                }
            }
        }
        let image = image.ok_or("no image.tar inside the gpkg")?;
        tar(vec!["-xf".into(), image.display().to_string(), "-C".into(), dest.display().to_string()])?;
        // gpkg images keep the files under a top-level "image/" directory
        let inner = dest.join("image");
        if inner.is_dir() {
            for e in std::fs::read_dir(&inner).map_err(|e| e.to_string())?.flatten() {
                std::fs::rename(e.path(), dest.join(e.file_name())).map_err(|e| e.to_string())?;
            }
            let _ = std::fs::remove_dir(&inner);
        }
        Ok(())
    } else {
        tar(vec!["-xjf".into(), binpkg.display().to_string(), "-C".into(), dest.display().to_string()])
    }
}

fn tree_bytes(d: &Path) -> u64 {
    let mut n = 0;
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
        if m.is_dir() {
            n += tree_bytes(&e.path());
        } else if m.is_file() {
            n += m.len();
        }
    }
    n
}

/// `chmod -R a+rX` without running chmod: readable files, searchable directories, executables kept
/// executable. Symlinks are left alone.
fn open_for_reading(d: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(m) = std::fs::symlink_metadata(d) else { return };
    if m.file_type().is_symlink() {
        return;
    }
    let mode = m.permissions().mode();
    let add = if m.is_dir() || mode & 0o111 != 0 { 0o555 } else { 0o444 };
    let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode | add));
    if m.is_dir() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            open_for_reading(&e.path());
        }
    }
}

const BIN_DIRS: [&str; 4] = ["usr/bin", "bin", "usr/sbin", "sbin"];

/// The program to time: the one named like the package, else the first in the bin directories.
pub fn main_program(root: &Path, pn: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut all: Vec<PathBuf> = BIN_DIRS
        .iter()
        .flat_map(|d| std::fs::read_dir(root.join(d)).into_iter().flatten().flatten().map(|e| e.path()))
        .filter(|p| std::fs::metadata(p).map_or(false, |m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .collect();
    all.sort();
    all.iter().find(|p| p.file_name().map_or(false, |n| n == pn)).cloned().or_else(|| all.first().cloned())
}

/// `cmd` with its first word replaced by the variant's own program of that name.
fn resolve_cmd(root: &Path, cmd: &str) -> Result<Vec<String>, String> {
    let mut w = shell_words::split(cmd).map_err(|e| format!("bench command: {e}"))?;
    let first = w.first().cloned().ok_or("empty bench command")?;
    let own = BIN_DIRS.iter().map(|d| root.join(d).join(&first)).find(|p| p.is_file()).ok_or_else(|| format!("'{first}' is not a program of this package"))?;
    w[0] = own.display().to_string();
    Ok(w)
}

fn lib_path(root: &Path) -> String {
    ["usr/lib64", "usr/lib", "lib64", "lib"].iter().map(|d| root.join(d)).filter(|d| d.is_dir()).map(|d| d.display().to_string()).collect::<Vec<_>>().join(":")
}

#[derive(Debug)]
pub struct RunStats {
    pub wall_ms: Vec<f64>,
    pub cpu_ms: Vec<f64>,
    pub max_rss_kib: u64,
}

/// Runs `argv` `runs` times (after one warm-up), stdin/stdout/stderr closed, each run limited to
/// 10 s. Wall time from the clock, CPU time and peak RSS from wait4's rusage. Under sudo the program
/// runs as the invoking user, never as root.
pub fn time_runs(argv: &[String], env: &[(String, String)], runs: usize) -> Result<RunStats, String> {
    use std::os::unix::process::CommandExt;
    let mut st = RunStats { wall_ms: Vec::new(), cpu_ms: Vec::new(), max_rss_kib: 0 };
    let as_user = crate::notify::invoking_uid(std::env::var("SUDO_UID").ok().as_deref());
    for i in 0..=runs {
        let mut c = std::process::Command::new(&argv[0]);
        c.args(&argv[1..]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        for (k, v) in env {
            c.env(k, v);
        }
        // SAFETY: geteuid has no preconditions.
        if let (Some(u), 0) = (as_user, unsafe { libc::geteuid() }) {
            c.uid(u).gid(crate::runner::permissions::primary_gid(u).unwrap_or(u));
        }
        let t0 = std::time::Instant::now();
        let child = c.spawn().map_err(|e| format!("cannot run {}: {e}", argv[0]))?;
        let pid = child.id() as libc::pid_t;
        // A watchdog kills a run that takes longer than 10 s; the measuring thread blocks in wait4,
        // so the end of the run is seen at once (polling added ~0.1 ms to every figure).
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let dog = {
            let done = done.clone();
            std::thread::spawn(move || {
                if rx.recv_timeout(std::time::Duration::from_secs(10)).is_err() && !done.load(std::sync::atomic::Ordering::SeqCst) {
                    // SAFETY: our own child, not reaped yet (`done` is set right after wait4).
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                    return true;
                }
                false
            })
        };
        let mut status = 0;
        // SAFETY: rusage is filled by wait4 for our own child.
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::wait4(pid, &mut status, 0, &mut ru) };
        let wall = t0.elapsed().as_secs_f64() * 1000.0;
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = tx.send(());
        let killed = dog.join().unwrap_or(false);
        if r != pid {
            return Err(format!("wait4: {}", std::io::Error::last_os_error()));
        }
        if killed {
            return Err(format!("`{}` did not finish within 10 s (it may wait for input); give --bench-cmd", argv.join(" ")));
        }
        std::mem::forget(child); // reaped by wait4 above
        if !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
            return Err(format!("`{}` failed (status {status})", argv.join(" ")));
        }
        if i == 0 {
            continue; // warm-up: page cache, dynamic loader
        }
        let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
        st.wall_ms.push(wall);
        st.cpu_ms.push(tv(ru.ru_utime) + tv(ru.ru_stime));
        st.max_rss_kib = st.max_rss_kib.max(ru.ru_maxrss as u64);
    }
    Ok(st)
}

fn median(v: &[f64]) -> Option<f64> {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    (!s.is_empty()).then(|| s[s.len() / 2])
}

/// Unpacks and measures every variant of `cp`.
pub fn measure(ctx: &Ctx, cp: &str, after: &After) -> Result<Vec<Measured>> {
    let root = variants_root(ctx);
    let pn = cp.rsplit('/').next().unwrap_or(cp).to_string();
    let work = pkg_dir(&root, cp).join(".bench");
    let _ = std::fs::remove_dir_all(&work);
    let mut out = Vec::new();
    for l in list(&root).into_iter().filter(|l| l.package == cp) {
        let name = l.variant.name.clone();
        let pkgs = binpkgs(&variant_dir(&root, cp, &name));
        let mut m = Measured { name: name.clone(), binpkg_bytes: l.bytes, installed_bytes: 0, command: None, runs: 0, startup_ms_median: None, cpu_ms_mean: None, max_rss_kib: None, note: None };
        let dest = work.join(&name).join("root");
        let unpack = pkgs.last().ok_or_else(|| "no binary package".to_string()).and_then(|b| extract(&ctx.exec, b, &work.join(&name), &dest));
        if let Err(e) = unpack {
            m.note = Some(format!("could not unpack: {e}"));
            out.push(m);
            continue;
        }
        // the unprivileged user must be able to read and run the unpacked files
        open_for_reading(&work);
        m.installed_bytes = tree_bytes(&dest);
        let argv = match &after.bench_cmd {
            Some(c) => resolve_cmd(&dest, c),
            None => main_program(&dest, &pn).map(|p| vec![p.display().to_string(), "--version".into()]).ok_or_else(|| "no program in the package (a library?): give --bench-cmd to time something that uses it".to_string()),
        };
        match argv {
            Err(e) => m.note = Some(e),
            Ok(argv) => {
                let shown: Vec<String> = argv.iter().map(|a| a.strip_prefix(&dest.display().to_string()).map(|r| r.to_string()).unwrap_or_else(|| a.clone())).collect();
                m.command = Some(shown.join(" "));
                let env = vec![("LD_LIBRARY_PATH".to_string(), lib_path(&dest))];
                let mut runs = after.runs.unwrap_or(20);
                // a slow program gets fewer runs
                if let Ok(probe) = time_runs(&argv, &env, 1) {
                    if probe.wall_ms.first().map_or(false, |w| *w > 500.0) {
                        runs = runs.min(3);
                    }
                }
                match time_runs(&argv, &env, runs) {
                    Ok(st) => {
                        m.runs = runs;
                        m.startup_ms_median = median(&st.wall_ms);
                        m.cpu_ms_mean = (!st.cpu_ms.is_empty()).then(|| st.cpu_ms.iter().sum::<f64>() / st.cpu_ms.len() as f64);
                        m.max_rss_kib = Some(st.max_rss_kib);
                    }
                    Err(e) => m.note = Some(e),
                }
            }
        }
        out.push(m);
    }
    let _ = std::fs::remove_dir_all(&work);
    Ok(out)
}

/// The comparison table; the best value in each row is marked.
pub fn render_table(ms: &[Measured]) -> String {
    let human = crate::workflow::clean_report::human;
    let mut s = String::new();
    s.push_str(&format!("  {:<18}", ""));
    for m in ms {
        s.push_str(&format!("{:>16}", m.name));
    }
    s.push('\n');
    let row = |label: &str, vals: Vec<Option<f64>>, fmt: &dyn Fn(f64) -> String| -> String {
        let w = winner(&vals);
        let mut r = format!("  {label:<18}");
        for (i, v) in vals.iter().enumerate() {
            let cell = match v {
                Some(x) => format!("{}{}", fmt(*x), if w == Some(i) { " ◀" } else { "  " }),
                None => "–  ".into(),
            };
            r.push_str(&format!("{cell:>16}"));
        }
        r.push('\n');
        r
    };
    s.push_str(&row("binary package", ms.iter().map(|m| Some(m.binpkg_bytes as f64)).collect(), &|x| human(x as u64)));
    s.push_str(&row("installed size", ms.iter().map(|m| Some(m.installed_bytes as f64)).collect(), &|x| human(x as u64)));
    s.push_str(&row("startup (median)", ms.iter().map(|m| m.startup_ms_median).collect(), &|x| format!("{x:.2} ms")));
    s.push_str(&row("CPU time (mean)", ms.iter().map(|m| m.cpu_ms_mean).collect(), &|x| format!("{x:.2} ms")));
    s.push_str(&row("peak RAM", ms.iter().map(|m| m.max_rss_kib.map(|k| k as f64)).collect(), &|x| human(x as u64 * 1024)));
    if let Some(c) = ms.iter().find_map(|m| m.command.clone()) {
        s.push_str(&format!("  timed: `{c}`, {} runs each after a warm-up; ◀ = clearly best (differences under 2% are a tie)\n", ms.iter().map(|m| m.runs).max().unwrap_or(0)));
    }
    let v = verdict(ms);
    if !v.is_empty() {
        s.push_str(&format!("  {v}\n"));
    }
    for m in ms {
        if let Some(n) = &m.note {
            s.push_str(&format!("  {}: {n}\n", m.name));
        }
    }
    s
}

/// Index of the clearly lowest value (more than 2% below every other); None for a tie or one value.
pub fn winner(vals: &[Option<f64>]) -> Option<usize> {
    let known: Vec<(usize, f64)> = vals.iter().enumerate().filter_map(|(i, v)| v.map(|x| (i, x))).collect();
    if known.len() < 2 {
        return None;
    }
    let (bi, best) = known.iter().cloned().fold((0, f64::INFINITY), |a, b| if b.1 < a.1 { b } else { a });
    known.iter().filter(|(i, _)| *i != bi).all(|(_, x)| best < x * 0.98).then_some(bi)
}

/// One plain sentence: which variant wins what, by how much.
pub fn verdict(ms: &[Measured]) -> String {
    let mut parts = Vec::new();
    let rows: [(&str, Vec<Option<f64>>); 4] = [
        ("faster startup", ms.iter().map(|m| m.startup_ms_median).collect()),
        ("less CPU time", ms.iter().map(|m| m.cpu_ms_mean).collect()),
        ("less RAM", ms.iter().map(|m| m.max_rss_kib.map(|k| k as f64)).collect()),
        ("smaller", ms.iter().map(|m| Some(m.installed_bytes as f64)).collect()),
    ];
    for (what, vals) in rows {
        if let Some(i) = winner(&vals) {
            let best = vals[i].unwrap_or(0.0);
            let next = vals.iter().enumerate().filter(|(j, _)| *j != i).filter_map(|(_, v)| *v).fold(f64::INFINITY, f64::min);
            parts.push(format!("{} {what} ({:.0}% less)", ms[i].name, (1.0 - best / next) * 100.0));
        }
    }
    if parts.is_empty() {
        "No clear difference between the variants.".into()
    } else {
        format!("In short: {}.", parts.join(", "))
    }
}

/// Measures, shows the table, and asks which variant to keep: that one is installed and the others
/// are deleted. "both" keeps everything for later.
pub fn compare_and_choose(ctx: &Ctx, cp: &str, after: &After, p: &mut dyn Prompter) -> Result<i32> {
    println!("\nComparing the variants of {cp} (each is unpacked to a temporary directory and run there)...");
    let ms = measure(ctx, cp, after)?;
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "package": cp, "variants": ms }));
        return Ok(0);
    }
    print!("{}", render_table(&ms));
    let names: Vec<String> = ms.iter().map(|m| m.name.clone()).collect();
    crate::maint::record(ctx, "variant bench", &format!("{cp} [{}]", names.join(", ")), 0);
    let q = format!("\nKeep which? {} — installs it and deletes the other(s); 'both' keeps all for later; Enter = decide later: ", names.join(" / "));
    let answer = p.ask(&q)?.unwrap_or_default().trim().to_string();
    if answer.is_empty() || answer.eq_ignore_ascii_case("both") {
        println!("Kept all. Later: sudo port variant pick {cp} <{}>   then   sudo port variant drop {cp}", names.join("|"));
        return Ok(0);
    }
    if !names.contains(&answer) {
        println!("No variant '{answer}'; nothing changed. Later: sudo port variant pick {cp} <{}>", names.join("|"));
        return Ok(crate::exitcode::CANCELLED);
    }
    let code = pick(ctx, cp, &answer, false)?;
    if code == 0 {
        // the picked one is now marked; drop removes every other variant
        drop_unpicked(ctx, cp)?;
    }
    Ok(code)
}

fn drop_unpicked(ctx: &Ctx, cp: &str) -> Result<()> {
    let root = variants_root(ctx);
    let mut gone = Vec::new();
    for l in list(&root).into_iter().filter(|l| l.package == cp && !l.picked) {
        std::fs::remove_dir_all(variant_dir(&root, cp, &l.variant.name))?;
        gone.push(l.variant.name);
    }
    if !gone.is_empty() {
        println!("Deleted the other variant(s): {}", gone.join(", "));
        crate::maint::record(ctx, "variant drop", &format!("{cp} {}", gone.join(" ")), 0);
    }
    Ok(())
}

/// `port variant bench <pkg>`: compare variants already built.
pub fn cmd_bench(ctx: &Ctx, package: &str, after: &After, p: &mut dyn Prompter) -> Result<i32> {
    let cp = find_package(&variants_root(ctx), package)?;
    if !dry_run() {
        require_root(ctx.euid, "variant bench", &format!("variant bench {cp}"))?;
    }
    compare_and_choose(ctx, &cp, after, p)
}

pub fn cmd_list(ctx: &Ctx) -> Result<i32> {
    let l = list(&variants_root(ctx));
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "variants": l }));
        return Ok(0);
    }
    if l.is_empty() {
        println!("No variants built. Build two with:  sudo port variant <pkg> --a '<flags>' --b '<flags>'");
        return Ok(0);
    }
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let mut last = String::new();
    for v in &l {
        if v.package != last {
            let iv = vdb::versions_of(&installed, &v.package);
            println!("{}  (installed: {})", v.package, if iv.is_empty() { "no".into() } else { iv.join(", ") });
            last = v.package.clone();
        }
        let (y, mo, d, h, mi, _) = crate::runner::logging::civil_from_epoch(v.variant.built_at);
        println!(
            "  {} {:<10} {:<24} {:>9}  built {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}  +{}{}",
            if v.picked { "*" } else { " " },
            v.variant.name,
            v.variant.cpv,
            crate::workflow::clean_report::human(v.bytes),
            if v.variant.flags.is_empty() { "(no flags)" } else { &v.variant.flags },
            if v.variant.use_flags.is_empty() { String::new() } else { format!("  USE={}", v.variant.use_flags) }
        );
    }
    println!("\n* = installed by `port variant pick`.  Swap: sudo port variant pick <pkg> <name>   Drop: sudo port variant drop <pkg>");
    Ok(0)
}

pub fn cmd_pick(ctx: &Ctx, package: &str, name: &str, p: &mut dyn Prompter) -> Result<i32> {
    let _ = p;
    pick(ctx, package, name, true)
}

/// Installs one variant; `announce` adds the "others stay available" hint.
fn pick(ctx: &Ctx, package: &str, name: &str, announce: bool) -> Result<i32> {
    let root = variants_root(ctx);
    let cp = find_package(&root, package)?;
    let all: Vec<Listed> = list(&root).into_iter().filter(|l| l.package == cp).collect();
    let Some(v) = all.iter().find(|l| l.variant.name == name) else {
        return Err(PortError::Precondition(format!("{cp} has no variant '{name}' (have: {})", all.iter().map(|l| l.variant.name.as_str()).collect::<Vec<_>>().join(", "))).into());
    };
    // --buildpkg=n: installing must not pack the package again into the variant's PKGDIR
    let mut args = vec!["--ask".to_string(), "--usepkgonly".into(), "--buildpkg=n".into()];
    args.extend(base_args().into_iter().filter(|a| a != "--usepkg=n"));
    args.push(format!("={}", v.variant.cpv));
    let dir = variant_dir(&root, &cp, name);
    let wf = Workflow {
        name: format!("Install variant {name} of {cp}"),
        invocation: format!("variant pick {cp} {name}"),
        // The variant was built here by root into a root-only PKGDIR, so it carries no signature:
        // a system that requires signed gpkgs (FEATURES=binpkg-request-signature) would refuse it.
        steps: vec![CommandStep::new(&format!("Install variant {name}"), "emerge", args)
            .root()
            .mode(RunMode::Progress)
            .env(vec![("PKGDIR".into(), dir.display().to_string()), ("FEATURES".into(), "-binpkg-request-signature".into())])
            .note("Installing port's own local build: signature checks for binary packages are off for this one emerge only.")],
        stop_on_failure: true,
    };
    if !dry_run() {
        require_root(ctx.euid, "variant pick", &format!("variant pick {cp} {name}"))?;
    }
    let code = run_workflow(ctx, &wf)?;
    if code == 0 && !dry_run() {
        std::fs::write(pkg_dir(&root, &cp).join(PICKED), name)?;
        if announce {
            println!("Installed variant {name} of {cp}. The other variants stay available: port variant list");
        } else {
            println!("Installed variant {name} of {cp}.");
        }
    }
    crate::maint::record(ctx, "variant pick", &format!("{cp} {name}"), code);
    Ok(code)
}

/// Removes the named variant, or every variant that is not the picked one.
pub fn cmd_drop(ctx: &Ctx, package: &str, name: Option<&str>, p: &mut dyn Prompter) -> Result<i32> {
    let root = variants_root(ctx);
    let cp = find_package(&root, package)?;
    let all: Vec<Listed> = list(&root).into_iter().filter(|l| l.package == cp).collect();
    let picked = all.iter().find(|l| l.picked).map(|l| l.variant.name.clone());
    let doomed: Vec<&Listed> = match name {
        Some(n) => all.iter().filter(|l| l.variant.name == n).collect(),
        None => all.iter().filter(|l| !l.picked).collect(),
    };
    if doomed.is_empty() {
        println!("Nothing to drop for {cp}{}.", name.map(|n| format!(" (no variant '{n}')")).unwrap_or_default());
        return Ok(0);
    }
    if picked.is_none() && name.is_none() {
        println!("No variant of {cp} was picked, so this drops all of them.");
    }
    for d in &doomed {
        println!("  drop {} ({}){}", d.variant.name, crate::workflow::clean_report::human(d.bytes), if d.picked { "  — the installed one; the installed package itself stays" } else { "" });
    }
    if dry_run() {
        println!("Dry run: nothing was removed.");
        return Ok(0);
    }
    require_root(ctx.euid, "variant drop", &format!("variant drop {cp}"))?;
    if !yes(p, "Delete these binary packages? [y/N] ")? {
        println!("Nothing was changed.");
        return Ok(crate::exitcode::CANCELLED);
    }
    for d in &doomed {
        std::fs::remove_dir_all(variant_dir(&root, &cp, &d.variant.name))?;
        if d.picked {
            let _ = std::fs::remove_file(pkg_dir(&root, &cp).join(PICKED));
        }
    }
    if list(&root).iter().all(|l| l.package != cp) {
        let _ = std::fs::remove_dir_all(pkg_dir(&root, &cp));
        if let Some(cat) = pkg_dir(&root, &cp).parent() {
            let _ = std::fs::remove_dir(cat);
        }
    }
    let names: Vec<&str> = doomed.iter().map(|d| d.variant.name.as_str()).collect();
    crate::maint::record(ctx, "variant drop", &format!("{cp} {}", names.join(" ")), 0);
    println!("Dropped: {}", names.join(", "));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_runs_and_failures() {
        let st = time_runs(&["/bin/true".to_string()], &[], 3).unwrap();
        assert_eq!(st.wall_ms.len(), 3);
        assert!(st.wall_ms.iter().all(|w| *w > 0.0 && *w < 1000.0));
        assert!(time_runs(&["/bin/false".to_string()], &[], 1).unwrap_err().contains("failed"));
        assert!(time_runs(&["/nonexistent/x".to_string()], &[], 1).unwrap_err().contains("cannot run"));
    }

    #[test]
    fn winner_needs_a_clear_margin() {
        assert_eq!(winner(&[Some(1.0), Some(2.0)]), Some(0));
        assert_eq!(winner(&[Some(100.0), Some(99.0)]), None, "1% is a tie");
        assert_eq!(winner(&[Some(5.0), None]), None);
        assert_eq!(winner(&[Some(3.0), Some(3.0)]), None);
    }
}
