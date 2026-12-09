//! Commands that change installed packages or repositories: update, install, remove, clean,
//! sync, raw emerge, plus package resolution.
use super::*;

pub(crate) fn stale_warning(ctx: &Ctx) {
    if ctx.exec.which("eix").is_some() {
        let st = index_state(&ctx.cfg.paths.eix_cache, &ctx.cfg.paths.repos_dir);
        if let Some(h) = stale_hint(&st) {
            eprintln!("warning: {h}");
        }
    }
}

pub(crate) fn eix_ready(ctx: &Ctx) -> Result<(), PortError> {
    if !ctx.cfg.resolver.use_eix {
        return Err(PortError::Config(
            "resolver.use_eix is false; pass category-qualified atoms or enable it".into(),
        ));
    }
    require_tool(&ctx.exec, "eix", "Fuzzy package resolution requires it. Install it, or pass a category-qualified atom such as app-editors/neovim.")
}

/// Where package lookups go: port's index when it is fresh (no subprocess), else eix.
pub enum Lookup<'a> {
    Index(Box<crate::index::Loaded>),
    Eix(EixSource<'a>),
}

impl PackageSource for Lookup<'_> {
    fn search(&self, q: &str, m: SearchMode) -> Result<Vec<crate::backend::eix::Candidate>, PortError> {
        match self {
            Lookup::Index(l) => l.search(q, m),
            Lookup::Eix(e) => e.search(q, m),
        }
    }
    fn search_all(&self, q: &str, modes: &[SearchMode]) -> Vec<Result<Vec<crate::backend::eix::Candidate>, PortError>> {
        match self {
            Lookup::Index(l) => l.search_all(q, modes),
            Lookup::Eix(e) => e.search_all(q, modes),
        }
    }
}

/// `port index`: rebuild port's package index (root), or `--status`.
pub fn cmd_index(ctx: &Ctx, status: bool) -> Result<i32> {
    let Some(path) = ctx.cfg.paths.index.clone() else {
        println!("The index is off ([paths] index = \"\").");
        return Ok(1);
    };
    let inp = crate::index::Inputs::from_config(&ctx.cfg);
    if status {
        let t = std::time::Instant::now();
        let Some(l) = crate::index::Loaded::open(&path) else {
            println!("No index at {} yet. Build it: sudo port index", path.display());
            return Ok(1);
        };
        let state = crate::index::freshness(&l.header, &inp);
        let versions: usize = l.all().iter().map(|p| p.versions.len()).sum();
        println!("{}: {} packages, {} versions, {} KiB, repositories: {}", path.display(), l.len(), versions, std::fs::metadata(&path).map_or(0, |m| m.len() / 1024), l.header.repos.join(", "));
        println!("ACCEPT_KEYWORDS: {}   ARCH: {}", l.header.accept_keywords, l.header.arch);
        println!(
            "State: {} (checked in {:.1} ms)",
            match state {
                crate::index::Freshness::Fresh => "fresh",
                crate::index::Freshness::ConfigChanged => "a mask/keyword file changed: visibility is recomputed when read",
                crate::index::Freshness::Stale => "stale (the repositories changed): sudo port index",
            },
            t.elapsed().as_secs_f64() * 1000.0
        );
        return Ok(if state == crate::index::Freshness::Stale { 1 } else { 0 });
    }
    if !dry_run() {
        require_root(ctx.euid, "index", "index")?;
    } else {
        println!("[dry-run] would rebuild {}", path.display());
        return Ok(0);
    }
    let t = std::time::Instant::now();
    let (pkgs, vers) = crate::index::refresh(&ctx.cfg, &ctx.exec, &path).map_err(PortError::Precondition)?;
    println!("Index: {pkgs} packages, {vers} versions from {} repositories in {:.2} s -> {}", inp.repos.len(), t.elapsed().as_secs_f64(), path.display());
    Ok(0)
}

/// The index when it is fresh; otherwise eix, checked and warned about as before.
pub fn lookup(ctx: &Ctx) -> Result<Lookup<'_>, PortError> {
    if let Some(l) = crate::index::open_fresh(&ctx.cfg, &ctx.exec, ctx.euid) {
        return Ok(Lookup::Index(Box::new(l)));
    }
    eix_ready(ctx)?;
    stale_warning(ctx);
    Ok(Lookup::Eix(EixSource { exec: &ctx.exec }))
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
    let src = lookup(ctx)?;
    Ok(resolve_all(&src, installed, queries, &opts, p)?)
}

pub fn cmd_update(ctx: &Ctx, a: &UpdateArgs) -> Result<i32> {
    if a.fast {
        return cmd_update_fast(ctx, a, &mut StdioPrompter);
    }
    let fresh = if a.pretend || a.sync || !ctx.cfg.update.sync { None } else { update::sync_is_fresh(&ctx.cfg) };
    if let Some(age) = fresh {
        println!(
            "Repositories synced {} (less than {} h): skipping the sync. `port update --sync` syncs anyway.",
            crate::backend::emergelog::age_words(age),
            ctx.cfg.update.min_sync_hours
        );
    }
    let opts = update::UpdateOptions {
        pretend: a.pretend,
        no_clean: a.no_clean,
        with_bdeps: a.with_bdeps,
        binpkg: a.bin.resolve(ctx.cfg.binpkg.mode),
        skip_sync: fresh.is_some(),
    };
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
    if !a.pretend && !opts.skip_sync {
        refresh_index(ctx);
    }
    if code == 0 && !a.pretend && !dry_run() && ctx.euid == 0 {
        mark_full_update(ctx);
    }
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
    cmd_install_opts(ctx, packages, &install::InstallOptions { pretend, binpkg, reinstall: false, autounmask: !no_autounmask, fast: None }, p)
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
    let yes = crate::resolver::selection::confirm(p, "Delete exactly these files? [y/N] ")?;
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
    let code = run_workflow(ctx, &update::build_sync(&ctx.cfg, &update_tools(ctx), true))?;
    refresh_index(ctx);
    Ok(code)
}

/// After a sync: brings port's index up to date (root, index on, something changed), so later
/// lookups, also as a user, read it instead of falling back to eix.
pub(crate) fn refresh_index(ctx: &Ctx) {
    let Some(path) = ctx.cfg.paths.index.as_ref() else { return };
    if ctx.euid != 0 || dry_run() {
        return;
    }
    let inp = crate::index::Inputs::from_config(&ctx.cfg);
    let current = crate::index::Loaded::open(path).map(|l| crate::index::freshness(&l.header, &inp));
    if current == Some(crate::index::Freshness::Fresh) || inp.repos.is_empty() {
        return;
    }
    let t = std::time::Instant::now();
    match crate::index::refresh(&ctx.cfg, &ctx.exec, path) {
        Ok((p, v)) => println!("port index: {p} packages, {v} versions ({:.2} s)", t.elapsed().as_secs_f64()),
        Err(e) => eprintln!("port: the package index was not refreshed: {e}"),
    }
}

pub fn cmd_raw_emerge(ctx: &Ctx, args: &[String]) -> Result<i32> {
    cmd_raw_emerge_with(ctx, args, &mut StdioPrompter)
}

/// Passthrough with a safety look first: notes and warnings go to stderr; dangerous combinations
/// need a typed `yes` (and are refused when there is no one to answer).
pub fn cmd_raw_emerge_with(ctx: &Ctx, args: &[String], p: &mut dyn Prompter) -> Result<i32> {
    let sudo = crate::notify::invoking_uid(std::env::var("SUDO_UID").ok().as_deref()).is_some();
    if ctx.cfg.security.refuses_under_sudo(ctx.euid, sudo) {
        return Err(crate::errors::PortError::Precondition(format!(
            "`port raw-emerge` is turned off under sudo ([security] sudo = \"restricted\" in {}); use the port commands, or run emerge as root directly",
            crate::config::SYSTEM_CONFIG
        ))
        .into());
    }
    require_tool(&ctx.exec, "emerge", "Portage is required.")?;
    let a = crate::emerge_guard::assess(args, ctx.cfg.behavior.auto_ask);
    for n in &a.notes {
        eprintln!("port: note: {n}");
    }
    for w in &a.warnings {
        eprintln!("port: WARNING: {w}");
    }
    if a.needs_typed_yes {
        let ok = p.ask("Type 'yes' to run this anyway: ").ok().flatten().is_some_and(|x| x.trim() == "yes");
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
