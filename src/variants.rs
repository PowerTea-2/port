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

/// The two build steps (and nothing else).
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

/// `port variant <pkg> --a FLAGS --b FLAGS [--a-use USE] [--b-use USE]`
pub fn cmd_build(ctx: &Ctx, package: &str, specs_in: &[(String, String, String)], p: &mut dyn Prompter) -> Result<i32> {
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let t = select_target(ctx, &installed, package, p)?;
    let mut specs: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut metas: Vec<Variant> = Vec::new();
    let etc_portage = ctx.cfg.paths.etc_dir.join("portage");
    for (name, flags, use_flags) in specs_in {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') || name.is_empty() {
            return Err(PortError::Selection(format!("variant name '{name}': letters, digits, - and _ only")).into());
        }
        let mut overrides = Vec::new();
        if !flags.trim().is_empty() {
            for var in [Var::Cflags, Var::Cxxflags] {
                overrides.push(Override { var, mode: Mode::Append, value: rebuild::validate_flags(var, flags)? });
            }
        }
        let eff = rebuild::compute_effective(&overrides, &|v| crate::backend::effective::effective_value(&ctx.exec, &etc_portage, &t.cat_pn, &t.atom(), v, false))?;
        let mut env = rebuild::env_pairs(&eff);
        if !use_flags.trim().is_empty() {
            if !use_flags.split_whitespace().all(|u| u.trim_start_matches('-').chars().all(|c| c.is_ascii_alphanumeric() || "_-+@.".contains(c))) {
                return Err(PortError::Selection(format!("'{use_flags}' is not a list of USE flags")).into());
            }
            env.push(("USE".into(), use_flags.trim().to_string()));
        }
        let get = |v: Var| eff.iter().find(|e| e.var == v).map(|e| e.value.clone()).unwrap_or_default();
        metas.push(Variant { name: name.clone(), cpv: t.cpv(), flags: flags.trim().into(), use_flags: use_flags.trim().into(), built_at: 0, cflags: get(Var::Cflags), cxxflags: get(Var::Cxxflags) });
        specs.push((name.clone(), env));
    }
    // Estimate before starting: two builds, two binary packages.
    let state = ctx.cfg.paths.state_dir.clone().unwrap_or_else(crate::runner::logging::default_state_dir);
    let hist = crate::backend::emergelog::durations(&ctx.cfg.paths.emerge_log, &state);
    let size: u64 = vdb::read_var(&vdb::pkg_dir(&ctx.cfg.paths.vdb, t.cat_pn.split('/').next().unwrap_or(""), t.cat_pn.split('/').nth(1).unwrap_or(""), &t.version), "SIZE").and_then(|s| s.parse().ok()).unwrap_or(0);
    println!("Variants of {} (dependencies must already be installed; nothing is installed now):", t.label());
    for m in &metas {
        println!("  {:<10} CFLAGS/CXXFLAGS += {}{}", m.name, if m.flags.is_empty() { "(unchanged)" } else { &m.flags }, if m.use_flags.is_empty() { String::new() } else { format!("   USE={}", m.use_flags) });
        println!("             -> CFLAGS=\"{}\"", m.cflags);
    }
    let e = crate::extras::eta(&hist, std::slice::from_ref(&t.cat_pn));
    if e.known > 0 {
        println!("Time: about {} per build from your history, {} for {} builds.", crate::extras::hms(e.secs), crate::extras::hms(e.secs * specs.len() as u64), specs.len());
    } else {
        println!("Time: unknown ({} has no recorded build in emerge.log); expect {} full builds.", t.cat_pn, specs.len());
    }
    if size > 0 {
        println!("Disk: up to {} for the binary packages (installed size {} each, compressed binpkgs are smaller), in {}.", crate::workflow::clean_report::human(size * specs.len() as u64), crate::workflow::clean_report::human(size), variants_root(ctx).display());
    }
    if let Some(free) = crate::preflight::free_bytes(&ctx.cfg.paths.portage_tmpdir) {
        if free < crate::preflight::LOW_DISK_BYTES {
            println!("  ! only {} free in {} for building", crate::workflow::clean_report::human(free), ctx.cfg.paths.portage_tmpdir.display());
        }
    }
    let wf = build_workflow(ctx, &t, &specs);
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
    for (name, _) in &specs {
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
        println!("\nBuilt: {}. Install one with:  sudo port variant pick {} <{}>", ok.join(", "), t.cat_pn, ok.join("|"));
    }
    crate::maint::record(ctx, "variant build", &format!("{} [{}]", t.cpv(), ok.join(", ")), report.code);
    Ok(report.code)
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
    let root = variants_root(ctx);
    let cp = find_package(&root, package)?;
    let all: Vec<Listed> = list(&root).into_iter().filter(|l| l.package == cp).collect();
    let Some(v) = all.iter().find(|l| l.variant.name == name) else {
        return Err(PortError::Precondition(format!("{cp} has no variant '{name}' (have: {})", all.iter().map(|l| l.variant.name.as_str()).collect::<Vec<_>>().join(", "))).into());
    };
    let mut args = vec!["--ask".to_string(), "--usepkgonly".into()];
    args.extend(base_args().into_iter().filter(|a| a != "--usepkg=n"));
    args.push(format!("={}", v.variant.cpv));
    let dir = variant_dir(&root, &cp, name);
    let wf = Workflow {
        name: format!("Install variant {name} of {cp}"),
        invocation: format!("variant pick {cp} {name}"),
        steps: vec![CommandStep::new(&format!("Install variant {name}"), "emerge", args).root().mode(RunMode::Progress).env(vec![("PKGDIR".into(), dir.display().to_string())])],
        stop_on_failure: true,
    };
    if !dry_run() {
        require_root(ctx.euid, "variant pick", &format!("variant pick {cp} {name}"))?;
    }
    let _ = p;
    let code = run_workflow(ctx, &wf)?;
    if code == 0 && !dry_run() {
        std::fs::write(pkg_dir(&root, &cp).join(PICKED), name)?;
        println!("Installed variant {name} of {cp}. The other variants stay available: port variant list");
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
