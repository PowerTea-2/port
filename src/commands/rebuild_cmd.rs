//! `port rebuild`: choosing the installed instance and rebuilding it with flag overrides.
use super::*;

pub(crate) fn pick_one<T: Clone>(p: &mut dyn Prompter, title: &str, labels: &[String], items: &[T]) -> Result<T> {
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
