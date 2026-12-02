//! `port autounmask`: the explicit check, list, revert and tidy.
use super::*;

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
pub(crate) fn journal_removed(ctx: &Ctx, removed: &[(std::path::PathBuf, Vec<String>)], reason: &str) {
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
pub(crate) type Row = (std::path::PathBuf, String, Option<config_journal::Entry>);

/// Block entries with their journal record (if any), plus journaled entries no longer in a block.
pub(crate) fn autounmask_rows(ctx: &Ctx) -> (Vec<Row>, Vec<config_journal::Entry>) {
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

pub(crate) fn autounmask_list(ctx: &Ctx) -> Result<i32> {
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

pub(crate) fn autounmask_revert(ctx: &Ctx, targets: &[String], all: bool, p: &mut dyn Prompter) -> Result<i32> {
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
