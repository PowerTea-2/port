//! Read-only commands: search, info, history, check, belongs, world, why, news, tune, verify.
use super::*;

pub fn cmd_search(ctx: &Ctx, a: &SearchArgs) -> Result<i32> {
    let src = lookup(ctx)?;
    // The vdb scan (thousands of small reads) overlaps with the eix processes.
    let vdb_path = ctx.cfg.paths.vdb.clone();
    let scan = std::thread::spawn(move || {
        let _slot = crate::scheduler::acquire(crate::scheduler::Class::ReadOnly);
        vdb::scan_names(&vdb_path) // only versions are shown
    });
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
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({
            "query": a.query,
            "count": ranked.len(),
            "results": ranked.iter().take(a.limit).map(|r| {
                let c = &r.candidate;
                serde_json::json!({"package": c.atom(), "version": c.best_version().map(|v| v.id.clone()), "status": c.status(), "installed": c.installed, "description": c.description})
            }).collect::<Vec<_>>(),
        }));
        return Ok(if ranked.is_empty() { 1 } else { 0 });
    }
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
    let plain = plain.split([':', '[']).next().unwrap_or(plain);
    let (cat, name) = plain.split_once('/').unwrap_or(("", plain));
    let key = match vdb::split_pf(name) {
        Some((pn, _)) if atom.starts_with(|c: char| "=~<>".contains(c)) => format!("{cat}/{pn}"),
        _ => format!("{cat}/{name}"),
    };
    if crate::jsonout::on() {
        return info_json(ctx, a, &atom, &key, &installed);
    }
    println!("{atom}");
    let src = lookup(ctx).ok();
    if let Some(src) = src {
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

/// `port info --json`: the eix record, plus per installed instance the requested vdb sections.
/// For a package that is not installed the sections need equery, which has no JSON: refused.
fn info_json(ctx: &Ctx, a: &InfoArgs, atom: &str, key: &str, installed: &[vdb::InstalledPkg]) -> Result<i32> {
    use serde_json::{json, Map, Value};
    let found = lookup(ctx).ok().and_then(|s| s.search(key, SearchMode::Atom).ok()).and_then(|f| f.into_iter().next());
    let inst: Vec<(String, std::path::PathBuf)> = vdb::instances(&ctx.cfg.paths.vdb)
        .into_iter()
        .filter(|(cpv, _)| cpv.split_once('/').and_then(|(c, pf)| vdb::split_pf(pf).map(|(n, _)| format!("{c}/{n}"))).as_deref() == Some(key))
        .collect();
    if inst.is_empty() && (a.deps || a.rdeps || a.uses || a.files) {
        return Err(PortError::Precondition(format!("{key} is not installed: --json covers --deps/--rdeps/--uses/--files of installed packages (the rest comes from equery, which has no JSON)")).into());
    }
    let instances: Vec<Value> = inst
        .iter()
        .map(|(cpv, dir)| {
            let mut o = Map::new();
            o.insert("cpv".into(), json!(cpv));
            if a.deps {
                o.insert("dependencies".into(), Value::Object(vdb::deps_of(dir).into_iter().map(|(var, atoms)| (var.to_string(), json!(atoms))).collect()));
            }
            if a.uses {
                let on: Vec<String> = vdb::read_var(dir, "USE").unwrap_or_default().split_whitespace().map(String::from).collect();
                let flags: Map<String, Value> = vdb::read_var(dir, "IUSE").unwrap_or_default().split_whitespace().map(|f| f.trim_start_matches(['+', '-'])).map(|f| (f.to_string(), json!(on.iter().any(|u| u == f)))).collect();
                o.insert("use".into(), Value::Object(flags));
            }
            if a.files {
                o.insert("files".into(), json!(vdb::contents(dir).into_iter().filter(|(k, _)| k != "dir").map(|(_, p)| p).collect::<Vec<_>>()));
            }
            Value::Object(o)
        })
        .collect();
    let mut out = json!({
        "atom": atom,
        "package": key,
        "installed": vdb::versions_of(installed, key),
        "description": found.as_ref().map(|c| c.description.clone()),
        "homepage": found.as_ref().map(|c| c.homepage.clone()),
        "available": found.as_ref().map(|c| c.versions.iter().map(|v| json!({ "version": v.id, "repository": v.repository, "slot": v.slot, "keywords": v.keywords, "masks": v.masks })).collect::<Vec<_>>()),
        "instances": instances,
    });
    if a.rdeps {
        out["required_by"] = json!(vdb::reverse_deps(&ctx.cfg.paths.vdb, key).into_iter().map(|(r, via)| json!({ "package": r, "via": via })).collect::<Vec<_>>());
    }
    crate::jsonout::emit(&out);
    Ok(0)
}

pub fn cmd_history(ctx: &Ctx, a: &HistoryArgs) -> Result<i32> {
    if crate::jsonout::on() {
        // always native: emlop's text is not structured
        let text = std::fs::read_to_string(&ctx.cfg.paths.emerge_log).map_err(|e| PortError::Precondition(format!("cannot read {}: {e}", ctx.cfg.paths.emerge_log.display())))?;
        let all = history::parse(&text);
        let state = ctx.cfg.paths.state_dir_or_default();
        let acts = workflow::actions::load(&workflow::actions::path_in(&state));
        crate::jsonout::emit(&serde_json::json!({
            "merges": all[all.len().saturating_sub(a.limit)..].iter().map(|e| serde_json::json!({
                "started": e.started, "package": e.package, "duration_secs": e.duration, "status": format!("{:?}", e.status).to_lowercase(),
            })).collect::<Vec<_>>(),
            "actions": acts[acts.len().saturating_sub(a.limit)..].iter().map(|x| serde_json::json!({
                "ts": x.ts, "command": x.command, "detail": x.detail, "exit": x.exit, "dry_run": x.dry_run,
            })).collect::<Vec<_>>(),
        }));
        return Ok(0);
    }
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

/// Journal locations: the primary (written) first, then the legacy per-user directory (read only).
pub(crate) fn journal_files(ctx: &Ctx) -> Vec<std::path::PathBuf> {
    match &ctx.cfg.paths.state_dir {
        Some(d) => vec![journal::path_in(d)],
        None => vec![
            journal::path_in(std::path::Path::new(crate::runner::logging::SYSTEM_STATE_DIR)),
            journal::path_in(&crate::runner::logging::default_state_dir()),
        ],
    }
}

pub(crate) fn journal_load(ctx: &Ctx) -> Vec<journal::Record> {
    journal::load_all(&journal_files(ctx))
}

/// Writes to the primary journal; falls back to the legacy one if that is not writable.
pub(crate) fn journal_write(ctx: &Ctx, r: &journal::Record) -> std::io::Result<std::path::PathBuf> {
    let mut last = None;
    for p in journal_files(ctx) {
        match journal::append_with_limit(&p, r, ctx.cfg.history.max_bytes) {
            Ok(()) => return Ok(p),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no journal location")))
}

pub(crate) fn print_journal(ctx: &Ctx, limit: usize) {
    let recs = journal_load(ctx);
    if !recs.is_empty() {
        println!("\n{}", journal::render(&recs, limit));
    }
    let state = ctx.cfg.paths.state_dir_or_default();
    let acts = workflow::actions::load(&workflow::actions::path_in(&state));
    if !acts.is_empty() {
        print!("\n{}", workflow::actions::render(&acts, limit));
    }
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
        if crate::jsonout::on() {
            crate::jsonout::emit(&serde_json::json!({ "package": a.package, "found": false }));
            return Ok(1);
        }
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
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "package": rec.atom, "found": true, "ok": verify::all_ok(&checks), "checks": checks }));
        return Ok(if verify::all_ok(&checks) { 0 } else { 1 });
    }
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
pub(crate) fn read_world(ctx: &Ctx) -> Result<Vec<String>, PortError> {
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
    writeln!(out, "{:<40} {:<14} {:<8} last built (UTC)", "atom", "version", "slot")?;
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
    let mut hits: Vec<String> = installed.iter().map(|p| p.atom()).filter(|a| a.split_once('/').is_some_and(|(_, n)| n == q.cat_pn)).collect();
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
    if crate::jsonout::on() {
        let deps = vdb::reverse_deps(&ctx.cfg.paths.vdb, &q.cat_pn);
        crate::jsonout::emit(&serde_json::json!({
            "package": q.cat_pn,
            "in_world": in_world,
            "required_by": deps.iter().map(|(cpv, via)| serde_json::json!({"package": cpv, "via": via})).collect::<Vec<_>>(),
        }));
        return Ok(0);
    }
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
/// An installed package with a newer installable version, as eix sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub package: String,
    pub installed: Vec<String>,
    pub available: String,
}

/// From `eix -u` candidates (installed versions filled in): the newest installable version, per
/// package, when it is newer than every installed one. Packages where that cannot be named are left out.
pub fn updates_from(cands: &[crate::backend::eix::Candidate]) -> Vec<Update> {
    use crate::backend::eix::Visibility;
    use crate::index::version::vercmp;
    cands
        .iter()
        .filter_map(|c| {
            let v = c.versions.iter().rev().find(|v| v.visibility() == Visibility::Visible)?;
            let newer = c.installed.iter().all(|i| vercmp(&v.id, i).is_gt());
            newer.then(|| Update { package: c.atom(), installed: c.installed.clone(), available: v.id.clone() })
        })
        .collect()
}

/// From port's index, per installed slot (see `index::update_targets`). The slot is named only
/// when more than one slot of the package is installed.
pub fn index_updates(l: &crate::index::Loaded, installed: &[vdb::InstalledPkg]) -> Vec<Update> {
    let mut slots: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for p in installed {
        *slots.entry(p.atom()).or_default() += 1;
    }
    use crate::index::Why;
    crate::index::update_targets(l, installed, &[], None)
        .into_iter()
        .filter(|t| matches!(t.why, Why::Newer | Why::Unverified | Why::SlotMoved))
        .map(|t| {
            let cp = t.atom.split(':').next().unwrap_or(&t.atom).to_string();
            let package = if slots.get(&cp).is_some_and(|n| *n > 1) { t.atom } else { cp };
            Update { package, installed: vec![t.installed], available: t.available }
        })
        .collect()
}

/// Installed packages with a newer installable version: from port's index when it is fresh
/// (a few ms), else from one `eix -u`.
pub fn update_list(ctx: &Ctx) -> Result<Vec<Update>> {
    let vdb_path = ctx.cfg.paths.vdb.clone();
    let scan = std::thread::spawn(move || vdb::scan_slots(&vdb_path));
    if let Some(l) = crate::index::open_fresh(&ctx.cfg, &ctx.exec, ctx.euid) {
        return Ok(index_updates(&l, &scan.join().unwrap_or_default()));
    }
    eix_ready(ctx)?;
    stale_warning(ctx);
    let r = ctx.exec.capture("eix", &["--xml".into(), "-u".into()]).map_err(|e| PortError::Eix(e.to_string()))?;
    let mut cands = if r.stdout.contains("<category") { crate::backend::eix::parse_xml(&r.stdout) } else { Vec::new() };
    if cands.is_empty() && r.outcome.code() > 1 {
        return Err(PortError::Eix(format!("eix -u failed (exit {}): {}", r.outcome.code(), r.stderr.trim())).into());
    }
    crate::resolver::fill_installed(&mut cands, &scan.join().unwrap_or_default());
    Ok(updates_from(&cands))
}

/// `port updates`: port's index or one `eix -u` instead of a full `emerge --pretend`. Approximate:
/// versions only, no USE changes or rebuilds; says so.
pub fn cmd_updates(ctx: &Ctx) -> Result<i32> {
    let list = update_list(ctx)?;
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({
            "count": list.len(),
            "approximate": true,
            "updates": list.iter().map(|u| serde_json::json!({"package": u.package, "installed": u.installed, "available": u.available})).collect::<Vec<_>>(),
        }));
        return Ok(0);
    }
    if list.is_empty() {
        println!("No updates found (eix compares versions only; `port update --pretend` gives the exact plan).");
        return Ok(0);
    }
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    writeln!(out, "{} package(s) can be updated:\n", list.len())?;
    let w = list.iter().map(|u| u.package.len()).max().unwrap_or(0);
    for u in &list {
        writeln!(out, "  {:<w$}  {} -> {}", u.package, u.installed.join(", "), u.available)?;
    }
    writeln!(out, "\nApproximate: versions only (no USE changes or rebuilds). Exact plan: port update --pretend. Update: sudo port update")?;
    Ok(0)
}

/// `port orphans`: what `emerge --depclean` would likely remove, with why, from the vdb and the
/// profile (no subprocess). Read-only; conservative (every `||` alternative counts as needed).
pub fn cmd_orphans(ctx: &Ctx) -> Result<i32> {
    use crate::backend::{profile, repos};
    use std::collections::BTreeSet;
    let portage = ctx.cfg.paths.etc_dir.join("portage");
    let repo_list = repos::load(std::path::Path::new(repos::DEFAULTS), &portage);
    let system = profile::system_set(&portage, &repo_list)
        .ok_or_else(|| PortError::Precondition(format!("cannot read the profile ({}), so @system is unknown; nothing is listed", portage.join("make.profile").display())))?;
    let cp_of = |a: &str| crate::workflow::autounmask::parse_atom(a).map(|x| x.cp);
    let world = read_world(ctx)?;
    let mut keep: BTreeSet<String> = world.iter().filter_map(|w| cp_of(w)).collect();
    keep.extend(system);
    let sets: Vec<String> = std::fs::read_to_string(ctx.cfg.paths.world_file.with_file_name("world_sets"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with('@') && !matches!(*l, "@system" | "@world" | "@selected" | "@profile"))
        .map(String::from)
        .collect();
    let installed: Vec<(String, String, BTreeSet<String>)> = vdb::instances(&ctx.cfg.paths.vdb)
        .into_iter()
        .filter_map(|(cpv, dir)| {
            let (cat, pf) = cpv.split_once('/')?;
            let cp = format!("{cat}/{}", vdb::split_pf(pf)?.0);
            let deps = vdb::DEP_VARS.iter().filter_map(|v| vdb::read_var(&dir, v)).flat_map(|t| vdb::dep_atoms(&t)).filter_map(|a| cp_of(&a)).collect();
            Some((cpv, cp, deps))
        })
        .collect();
    let list = crate::workflow::orphans::find(&installed, &keep);
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({
            "count": list.len(),
            "unexpanded_sets": sets,
            "orphans": list.iter().map(|o| serde_json::json!({"package": o.cpv, "only_needed_by": o.only_needed_by})).collect::<Vec<_>>(),
        }));
        return Ok(0);
    }
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if list.is_empty() {
        writeln!(out, "No orphans: every installed package is in @world or @system, or something installed needs it.")?;
    } else {
        writeln!(out, "{} installed package(s) nothing needs (not in @world or @system, no installed package depends on them):\n", list.len())?;
        for o in &list {
            match &o.only_needed_by {
                None => writeln!(out, "  {}", o.cpv)?,
                Some(by) => writeln!(out, "  {}  (only needed by {})", o.cpv, by.join(", "))?,
            }
        }
        writeln!(out, "\nA preview: `sudo port clean` runs emerge --depclean, which decides and asks first. Keep one: sudo emerge --noreplace <package>")?;
    }
    if !sets.is_empty() {
        writeln!(out, "note: the sets {} in world_sets are not expanded here; their members may be listed above.", sets.join(", "))?;
    }
    Ok(0)
}

/// `port size`: installed size per package (vdb `SIZE`, recorded at merge time) and per repository.
pub fn cmd_size(ctx: &Ctx, top: usize) -> Result<i32> {
    use crate::workflow::clean_report::human;
    let mut pkgs: Vec<(u64, String, String)> = vdb::instances(&ctx.cfg.paths.vdb)
        .into_iter()
        .map(|(cpv, dir)| {
            let size = vdb::read_var(&dir, "SIZE").and_then(|s| s.parse().ok()).unwrap_or(0);
            let repo = vdb::read_var(&dir, "repository").filter(|r| !r.is_empty()).unwrap_or_else(|| "(unknown)".into());
            (size, cpv, repo)
        })
        .collect();
    pkgs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut per_repo: std::collections::BTreeMap<&str, (u64, usize)> = std::collections::BTreeMap::new();
    for (s, _, r) in &pkgs {
        let e = per_repo.entry(r.as_str()).or_default();
        e.0 += s;
        e.1 += 1;
    }
    let total: u64 = pkgs.iter().map(|p| p.0).sum();
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({
            "total_bytes": total,
            "packages": pkgs.len(),
            "top": pkgs.iter().take(top).map(|(s, c, r)| serde_json::json!({"package": c, "bytes": s, "repository": r})).collect::<Vec<_>>(),
            "repositories": per_repo.iter().map(|(r, (s, n))| serde_json::json!({"repository": r, "bytes": s, "packages": n})).collect::<Vec<_>>(),
        }));
        return Ok(0);
    }
    if pkgs.is_empty() {
        println!("No installed packages found in {}.", ctx.cfg.paths.vdb.display());
        return Ok(0);
    }
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    writeln!(out, "{} installed package(s), {} in total. Biggest {}:\n", pkgs.len(), human(total), top.min(pkgs.len()))?;
    for (s, c, r) in pkgs.iter().take(top) {
        writeln!(out, "  {:>9}  {c}  ({r})", human(*s))?;
    }
    let mut repos: Vec<_> = per_repo.into_iter().collect();
    repos.sort_by_key(|r| std::cmp::Reverse(r.1 .0));
    writeln!(out, "\nPer repository:")?;
    for (r, (s, n)) in repos {
        writeln!(out, "  {:>9}  {r} ({n} package(s))", human(s))?;
    }
    writeln!(out, "\nSizes are what Portage recorded when each package was merged (files installed, not build space).")?;
    Ok(0)
}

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
    println!("\nRead them with:  sudo port news read");
    Ok(0)
}

/// `port news read`: `eselect news read new` (prints the unread items and marks them read), shown
/// in `less` on a terminal. less runs with LESSSECURE=1, so it cannot start a shell or editor.
pub fn cmd_news_read(ctx: &Ctx) -> Result<i32> {
    require_tool(&ctx.exec, "eselect", "It is needed to read news items.")?;
    if dry_run() {
        println!("Dry run: would run eselect news read new");
        return Ok(0);
    }
    let r = ctx.exec.capture("eselect", &["news".into(), "read".into(), "new".into()]).map_err(|e| PortError::Precondition(e.to_string()))?;
    if !r.outcome.success() {
        let why = format!("{}{}", r.stderr, r.stdout).trim().to_string();
        let hint = if ctx.euid != 0 { " (marking news read needs root: sudo port news read)" } else { "" };
        return Err(PortError::Precondition(format!("eselect news read failed (exit {}){hint}: {why}", r.outcome.code())).into());
    }
    if r.stdout.trim().is_empty() {
        println!("No unread news.");
        return Ok(0);
    }
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() && ctx.exec.which("less").is_some() {
        use std::io::Write;
        if let Ok(mut cmd) = ctx.exec.command_for("less", &["-R".into(), "-F".into(), "-X".into()]) {
            cmd.env("LESSSECURE", "1").stdin(std::process::Stdio::piped());
            if let Ok(mut child) = cmd.spawn() {
                if let Some(mut i) = child.stdin.take() {
                    let _ = i.write_all(r.stdout.as_bytes());
                }
                let _ = child.wait();
                println!("News marked as read.");
                return Ok(0);
            }
        }
    }
    print!("{}", r.stdout);
    println!("\nNews marked as read.");
    Ok(0)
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
        let note = "Collection is off ([tuning] collect = false); showing what is already recorded.";
        if crate::jsonout::on() { eprintln!("{note}") } else { println!("{note}") }
    }
    let runs = crate::tune::load_runs(&tuning_path(ctx));
    let advice = crate::tune::advise(&runs, profile);
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::to_value(&advice)?);
        return Ok(0);
    }
    print!("{}", crate::tune::render(&advice));
    Ok(0)
}
