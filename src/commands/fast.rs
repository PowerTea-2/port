//! Fast mode (`--fast` on sync, update and install): opt-in shortcuts that put speed first.
//!
//! - lookups and update checks read port's own index (no eix, no Python);
//! - the gentoo repository can be switched from rsync to a shallow git clone (`--to-git`), which
//!   turns a full-tree comparison and verification into fetching the latest commits;
//! - eix-update runs in the background instead of being waited for;
//! - `update --fast` asks Portage to resolve only the packages that have a newer version, instead
//!   of walking the whole @world graph; installs and updates build packages in parallel.
use super::*;
use std::path::{Path, PathBuf};

/// The repos.conf file `--to-git` writes; `--to-rsync` removes it.
pub const GIT_CONF: &str = "zz-port-gentoo-git.conf";
pub const MIRROR: &str = "https://github.com/gentoo-mirror/gentoo.git";
pub const RELEASE_KEY: &str = "/usr/share/openpgp-keys/gentoo-release.asc";
/// Fast mode suggests a full update when the last one is older than this.
pub const FULL_UPDATE_DAYS: u64 = 7;
const MARKER: &str = "last-full-update";

/// The repos.conf section `--to-git` writes. Signed commits are verified when the Gentoo release
/// key is installed (it is wherever rsync verification works).
pub fn git_conf(key: bool) -> String {
    let mut s = format!(
        "# Written by port (port sync --to-git). Undo: sudo port sync --to-rsync\n[gentoo]\nsync-type = git\nsync-uri = {MIRROR}\nsync-depth = 1\n"
    );
    if key {
        s.push_str(&format!("sync-git-verify-commit-signature = yes\nsync-openpgp-key-path = {RELEASE_KEY}\n"));
    }
    s
}

/// `(sync-type, location)` of the gentoo repository, as repos.conf layers it.
pub fn gentoo(defaults: &Path, portage_dir: &Path) -> Option<(String, PathBuf)> {
    let r = crate::backend::repos::load(defaults, portage_dir).into_iter().find(|r| r.name == "gentoo")?;
    Some((r.sync_type, r.location?))
}

fn portage_dir(ctx: &Ctx) -> PathBuf {
    ctx.cfg.paths.etc_dir.join("portage")
}

fn gentoo_here(ctx: &Ctx) -> Option<(String, PathBuf)> {
    gentoo(Path::new(crate::backend::repos::DEFAULTS), &portage_dir(ctx))
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Why the gentoo tree cannot be moved aside: DISTDIR or PKGDIR inside it, or repos.conf being a
/// single file (port only adds files to a repos.conf directory).
pub fn blockers(location: &Path, portage_dir: &Path, distdir: Option<&Path>, pkgdir: Option<&Path>) -> Vec<String> {
    let mut v = Vec::new();
    let rc = portage_dir.join("repos.conf");
    if rc.is_file() {
        v.push(format!("{} is a single file; port adds its own file to a repos.conf directory. Turn it into a directory first (mkdir, then move the file into it)", rc.display()));
    }
    for (name, d) in [("DISTDIR", distdir), ("PKGDIR", pkgdir)] {
        if let Some(d) = d.filter(|d| d.starts_with(location)) {
            v.push(format!("{name} ({}) is inside the gentoo tree, which is replaced. Move it out first (make.conf)", d.display()));
        }
    }
    v
}

fn portage_dirs(ctx: &Ctx) -> (Option<PathBuf>, Option<PathBuf>) {
    let r = ctx.exec.capture("portageq", &["envvar".into(), "-v".into(), "DISTDIR".into(), "PKGDIR".into()]).ok().filter(|r| r.outcome.success());
    let get = |k: &str| {
        r.as_ref()?.stdout.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).map(|v| PathBuf::from(v.trim().trim_matches('"'))).filter(|p| p.is_absolute())
    };
    (get("DISTDIR"), get("PKGDIR"))
}

/// Recreates `dir` empty with the owner and mode `like` had.
fn fresh_dir(dir: &Path, like: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    std::fs::create_dir(dir)?;
    std::os::unix::fs::chown(dir, Some(like.uid()), Some(like.gid()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(like.mode() & 0o7777))
}

fn sync_gentoo(ctx: &Ctx) -> Result<i32> {
    let wf = Workflow {
        name: "Sync gentoo".into(),
        invocation: "sync".into(),
        steps: vec![CommandStep::new(update::SYNC, "emaint", vec!["sync".into(), "-r".into(), "gentoo".into()]).root().mode(RunMode::Summarized)],
        stop_on_failure: true,
    };
    run_workflow(ctx, &wf)
}

/// `port sync --to-git`: gentoo from rsync to a shallow git clone. The rsync tree is moved aside
/// (same filesystem: instant) and put back if the first clone fails.
pub fn cmd_to_git(ctx: &Ctx, p: &mut dyn Prompter, ask: bool) -> Result<i32> {
    let Some((kind, location)) = gentoo_here(ctx) else {
        return Err(PortError::Precondition("no [gentoo] repository with a location in repos.conf".into()).into());
    };
    if kind == "git" {
        println!("gentoo already syncs with git ({}).", location.display());
        return Ok(0);
    }
    let pd = portage_dir(ctx);
    let conf = pd.join("repos.conf").join(GIT_CONF);
    let aside = with_suffix(&location, ".port-rsync");
    println!("Switch gentoo ({}) from {} to git:", location.display(), if kind.is_empty() { "no sync" } else { &kind });
    println!("  1. write {} (sync-type = git, {MIRROR}, depth 1{})", conf.display(), if Path::new(RELEASE_KEY).exists() { ", signed commits verified" } else { "" });
    println!("  2. move the current tree to {} (kept until you remove it)", aside.display());
    println!("  3. clone the tree once (a few hundred MB); later syncs fetch only new commits");
    if dry_run() {
        println!("Dry run: nothing was changed.");
        return Ok(0);
    }
    require_root(ctx.euid, "sync --to-git", "sync --to-git")?;
    if ctx.exec.which("git").is_none() {
        return Err(PortError::Precondition("git is needed: sudo port install dev-vcs/git".into()).into());
    }
    let (distdir, pkgdir) = portage_dirs(ctx);
    let mut why = blockers(&location, &pd, distdir.as_deref(), pkgdir.as_deref());
    if aside.exists() {
        why.push(format!("{} exists from an earlier switch; remove it first", aside.display()));
    }
    if !why.is_empty() {
        return Err(PortError::Precondition(format!("cannot switch gentoo to git:\n  {}", why.join("\n  "))).into());
    }
    if ask && !yes(p, "Switch now? [y/N] ")? {
        println!("Cancelled; nothing was changed.");
        return Ok(crate::exitcode::CANCELLED);
    }
    let meta = std::fs::metadata(&location).map_err(|e| PortError::Precondition(format!("{}: {e}", location.display())))?;
    std::fs::create_dir_all(conf.parent().unwrap_or(&pd))?;
    std::fs::write(&conf, git_conf(Path::new(RELEASE_KEY).exists()))?;
    let undo = |made_dir: bool| {
        if made_dir {
            let _ = std::fs::remove_dir_all(&location);
        }
        let _ = std::fs::rename(&aside, &location);
        let _ = std::fs::remove_file(&conf);
    };
    if let Err(e) = std::fs::rename(&location, &aside) {
        let _ = std::fs::remove_file(&conf);
        return Err(PortError::Precondition(format!("cannot move {} aside: {e}; nothing was changed", location.display())).into());
    }
    if let Err(e) = fresh_dir(&location, &meta) {
        undo(location.exists());
        return Err(PortError::Precondition(format!("cannot create {}: {e}; switched back, nothing was changed", location.display())).into());
    }
    let code = sync_gentoo(ctx)?;
    if code != 0 || !location.join(".git").exists() {
        undo(true);
        println!("The git clone did not complete: switched back to {kind}; nothing was changed.");
        return Ok(if code == 0 { 1 } else { code });
    }
    println!("gentoo now syncs with git. The old tree is at {}.", aside.display());
    if yes(p, "Remove the old tree now? [y/N] ")? {
        match std::fs::remove_dir_all(&aside) {
            Ok(()) => println!("Removed {}.", aside.display()),
            Err(e) => eprintln!("port: cannot remove {}: {e}", aside.display()),
        }
    } else {
        println!("Remove it later with: sudo rm -rf {}   (port sync --to-rsync puts it back)", aside.display());
    }
    refresh_index(ctx);
    Ok(0)
}

/// `port sync --to-rsync`: undoes `--to-git` (the rsync tree comes back, or is synced afresh).
pub fn cmd_to_rsync(ctx: &Ctx, p: &mut dyn Prompter) -> Result<i32> {
    let conf = portage_dir(ctx).join("repos.conf").join(GIT_CONF);
    if !conf.exists() {
        println!("port did not switch gentoo to git ({} does not exist); nothing to undo.", conf.display());
        return Ok(1);
    }
    let Some((_, location)) = gentoo_here(ctx) else {
        return Err(PortError::Precondition("no [gentoo] repository with a location in repos.conf".into()).into());
    };
    let (aside, git_tree) = (with_suffix(&location, ".port-rsync"), with_suffix(&location, ".port-git"));
    println!("Back to rsync: remove {}, move the git tree to {}, {}, then sync gentoo.", conf.display(), git_tree.display(), if aside.exists() { format!("put {} back", aside.display()) } else { "start an empty tree".into() });
    if dry_run() {
        println!("Dry run: nothing was changed.");
        return Ok(0);
    }
    require_root(ctx.euid, "sync --to-rsync", "sync --to-rsync")?;
    if git_tree.exists() {
        return Err(PortError::Precondition(format!("{} exists; remove it first", git_tree.display())).into());
    }
    if !yes(p, "Switch back now? [y/N] ")? {
        println!("Cancelled; nothing was changed.");
        return Ok(crate::exitcode::CANCELLED);
    }
    let saved = std::fs::read_to_string(&conf)?;
    let meta = std::fs::metadata(&location)?;
    std::fs::remove_file(&conf)?;
    std::fs::rename(&location, &git_tree)?;
    let restored = if aside.exists() { std::fs::rename(&aside, &location) } else { fresh_dir(&location, &meta) };
    let code = match restored {
        Ok(()) => sync_gentoo(ctx)?,
        Err(e) => {
            eprintln!("port: {e}");
            1
        }
    };
    if code != 0 {
        if location.exists() {
            let _ = std::fs::rename(&location, &aside);
        }
        let _ = std::fs::rename(&git_tree, &location);
        let _ = std::fs::write(&conf, saved);
        println!("The rsync sync failed: git is back in place; nothing was changed.");
        return Ok(code);
    }
    println!("gentoo syncs with rsync again. The git tree is at {}.", git_tree.display());
    if yes(p, "Remove it now? [y/N] ")? {
        let _ = std::fs::remove_dir_all(&git_tree);
    }
    refresh_index(ctx);
    Ok(0)
}

/// Starts eix-update detached and at low priority (fast mode does not wait for it).
pub(crate) fn background_eix(ctx: &Ctx) {
    use std::os::unix::process::CommandExt;
    if !ctx.cfg.update.eix_update || ctx.euid != 0 || dry_run() {
        return;
    }
    let Some(eix) = ctx.exec.which("eix-update") else { return };
    if update_tools(ctx).eix_by_sync_hook {
        return; // the sync already ran it
    }
    let mut c = match ctx.exec.which("nice") {
        Some(n) => {
            let mut c = std::process::Command::new(n);
            c.arg("-n19").arg(&eix);
            c
        }
        None => std::process::Command::new(&eix),
    };
    c.arg("-q").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).process_group(0);
    if c.spawn().is_ok() {
        println!("eix-update is running in the background (port reads its own index meanwhile).");
    }
}

fn declined_file(ctx: &Ctx) -> PathBuf {
    ctx.cfg.paths.state_dir_or_default().join("fast-declined")
}

/// An offer the user turned down once is not repeated (delete the state file to be asked again).
fn declined(ctx: &Ctx, key: &str) -> bool {
    std::fs::read_to_string(declined_file(ctx)).is_ok_and(|t| t.lines().any(|l| l.trim() == key))
}

fn remember_declined(ctx: &Ctx, key: &str) {
    use std::io::Write;
    let f = declined_file(ctx);
    let _ = std::fs::create_dir_all(f.parent().unwrap_or(Path::new("/")));
    if let Ok(mut h) = std::fs::OpenOptions::new().create(true).append(true).open(&f) {
        let _ = writeln!(h, "{key}");
    }
}

/// Asks once; a "no" is remembered.
fn offer(ctx: &Ctx, p: &mut dyn Prompter, key: &str, question: &str) -> Result<bool> {
    if declined(ctx, key) {
        return Ok(false);
    }
    let y = yes(p, question)?;
    if !y {
        remember_declined(ctx, key);
        println!("(Not asked again; to be asked again, remove {}.)", declined_file(ctx).display());
    }
    Ok(y)
}

/// Removes the execute bits of `hooks`: Portage runs only executable postsync hooks.
pub fn disable_hooks(hooks: &[PathBuf]) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    let mut errs = Vec::new();
    for h in hooks {
        let r = std::fs::metadata(h).and_then(|m| std::fs::set_permissions(h, std::fs::Permissions::from_mode(m.permissions().mode() & !0o111)));
        if let Err(e) = r {
            errs.push(format!("{}: {e}", h.display()));
        }
    }
    errs
}

/// How many repositories a sync touches (for `--jobs`).
fn synced_repos(ctx: &Ctx) -> usize {
    crate::backend::repos::synced_names(Path::new(crate::backend::repos::DEFAULTS), &portage_dir(ctx)).len()
}

/// `port sync --fast`.
pub fn cmd_sync_fast(ctx: &Ctx, p: &mut dyn Prompter) -> Result<i32> {
    if ctx.euid == 0 && !dry_run() {
        if gentoo_here(ctx).is_some_and(|(k, _)| k == "rsync") {
            println!("gentoo syncs with rsync: most of a sync is comparing and verifying the whole tree.");
            if offer(ctx, p, "git", "Switch it to git (one-time download; undo: sudo port sync --to-rsync)? [y/N] ")? {
                let c = cmd_to_git(ctx, p, false)?;
                if c != 0 {
                    return Ok(c);
                }
            }
        }
        let hooks = crate::backend::eix::sync_hooks(&portage_dir(ctx));
        if !hooks.is_empty() && ctx.exec.which("eix-update").is_some() {
            let names: Vec<String> = hooks.iter().map(|h| h.display().to_string()).collect();
            println!("The postsync hook {} runs eix-update inside every sync, which waits for it (seconds).", names.join(", "));
            println!("Without it, port refreshes eix itself: in the background after fast syncs, as a step after normal ones.");
            if offer(ctx, p, "eix-hook", &format!("Switch the hook off (undo: sudo chmod +x {})? [y/N] ", names.join(" ")))? {
                for e in disable_hooks(&hooks) {
                    eprintln!("port: {e}");
                }
            }
        }
    }
    let code = run_workflow(ctx, &update::build_sync_fast(&ctx.cfg, synced_repos(ctx)))?;
    refresh_index(ctx);
    background_eix(ctx);
    Ok(code)
}

fn marker(ctx: &Ctx) -> PathBuf {
    ctx.cfg.paths.state_dir_or_default().join(MARKER)
}

/// Called after a successful full (non-fast) update.
pub(crate) fn mark_full_update(ctx: &Ctx) {
    let _ = std::fs::write(marker(ctx), crate::runner::logging::now_secs_pub().to_string());
}

/// Days since the last full update through port, if known.
pub fn full_update_age_days(ctx: &Ctx) -> Option<u64> {
    let at: u64 = std::fs::read_to_string(marker(ctx)).ok()?.trim().parse().ok()?;
    Some(crate::runner::logging::now_secs_pub().saturating_sub(at) / 86_400)
}

fn fast_note(ctx: &Ctx) {
    println!("\nFast update: newer versions, slot moves, masked versions and USE rebuilds, per installed package. Not covered: dependency cleanup (depclean).");
    match full_update_age_days(ctx) {
        Some(d) if d < FULL_UPDATE_DAYS => println!("Last full update: {} ago.", if d == 0 { "today".to_string() } else { format!("{d} day(s)") }),
        Some(d) => println!("Last full update: {d} days ago. Run a full one now and then: sudo port update"),
        None => println!("Run a full update now and then: sudo port update"),
    }
}

/// Adds Portage's USE rebuilds (for installed packages not already a target).
pub fn add_rebuilds(targets: &mut Vec<crate::index::Target>, installed: &[vdb::InstalledPkg], rebuilds: &[crate::backend::usecheck::Rebuild]) {
    let by_cpf: std::collections::HashMap<String, &vdb::InstalledPkg> = installed.iter().map(|p| (format!("{}/{}-{}", p.category, p.name, p.version), p)).collect();
    for r in rebuilds {
        let Some(p) = by_cpf.get(&r.cpf) else { continue };
        let atom = if p.slot.is_empty() { p.atom() } else { format!("{}:{}", p.atom(), p.slot) };
        if targets.iter().any(|t| t.atom == atom || t.atom == p.atom()) {
            continue;
        }
        targets.push(crate::index::Target { atom, installed: p.version.clone(), available: p.version.clone(), repo: p.repo.clone(), why: crate::index::Why::UseFlags, detail: r.detail() });
    }
}

/// The targets grouped by reason, each line naming the repository the version comes from.
pub fn target_lines(targets: &[crate::index::Target]) -> Vec<String> {
    use crate::index::Why;
    let mut out = Vec::new();
    let aw = targets.iter().map(|t| t.atom.len()).max().unwrap_or(0);
    let rw = targets.iter().map(|t| t.repo.len()).max().unwrap_or(0);
    for why in [Why::Newer, Why::Unverified, Why::SlotMoved, Why::NewSlot, Why::Masked, Why::UseFlags] {
        let group: Vec<&crate::index::Target> = targets.iter().filter(|t| t.why == why).collect();
        if group.is_empty() {
            continue;
        }
        out.push(format!("  {} ({}):", why.label(), group.len()));
        for t in group {
            let change = match why {
                Why::UseFlags => format!("{}  ({})", t.installed, t.detail),
                Why::Masked => format!("{} (masked) -> best visible", t.installed),
                _ => format!("{} -> {}", t.installed, t.available),
            };
            out.push(format!("    {:<aw$}  {:<rw$}  {change}", t.atom, t.repo));
        }
    }
    out
}

/// How each repository was read, and how many installed packages came from each overlay.
pub fn repo_lines(h: &crate::index::Header, installed: &[vdb::InstalledPkg]) -> Vec<String> {
    let mut from: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for p in installed {
        *from.entry(p.repo.as_str()).or_default() += 1;
    }
    let mut out = vec!["Repositories:".to_string()];
    let w = h.repos.iter().map(String::len).max().unwrap_or(0);
    for (i, r) in h.repos.iter().enumerate() {
        let [cache, edb, text] = h.sources.get(i).copied().unwrap_or_default();
        let how = match (cache, edb, text) {
            (c, 0, 0) => format!("{c} versions from its metadata cache"),
            (0, e, 0) => format!("{e} versions from Portage's cache"),
            (c, e, t) => {
                let mut parts = Vec::new();
                if c > 0 {
                    parts.push(format!("{c} from its metadata cache"));
                }
                if e > 0 {
                    parts.push(format!("{e} from Portage's cache"));
                }
                parts.push(format!("{t} read from the ebuild (Portage checks keywords and slot)"));
                format!("{} versions: {}", c + e + t, parts.join(", "))
            }
        };
        let n = from.remove(r.as_str()).unwrap_or(0);
        let inst = if n > 0 { format!("; {n} installed") } else { String::new() };
        out.push(format!("  {r:<w$}  {how}{inst}"));
    }
    from.remove("");
    for (r, n) in from {
        out.push(format!("  {r:<w$}  not configured now: {n} installed package(s) left as they are"));
    }
    out
}

/// `port update --fast`.
pub fn cmd_update_fast(ctx: &Ctx, a: &UpdateArgs, p: &mut dyn Prompter) -> Result<i32> {
    let full = |why: &str| -> Result<i32> {
        println!("{why}; running the normal update.");
        cmd_update(ctx, &UpdateArgs { fast: false, ..a.clone() })
    };
    if ctx.cfg.paths.index.is_none() {
        return full("Fast update needs port's index ([paths] index is off)");
    }
    if !a.pretend && !dry_run() {
        require_root(ctx.euid, "update", "update --fast")?;
    }
    let fresh = if a.pretend || a.sync || !ctx.cfg.update.sync { None } else { update::sync_is_fresh(&ctx.cfg) };
    let synced = !a.pretend && ctx.cfg.update.sync && fresh.is_none();
    if let Some(age) = fresh {
        println!("Repositories synced {} (less than {} h): skipping the sync.", crate::backend::emergelog::age_words(age), ctx.cfg.update.min_sync_hours);
    }
    if synced {
        let c = cmd_sync_fast(ctx, p)?;
        if c != 0 && ctx.cfg.behavior.stop_on_failure {
            return Ok(c);
        }
    }
    let t = std::time::Instant::now();
    let Some(l) = crate::index::open_fresh(&ctx.cfg, &ctx.exec, ctx.euid) else {
        return full("port's index is not up to date (sudo port index)");
    };
    use crate::backend::usecheck;
    let mode = if ctx.cfg.update.changed_use {
        Some(usecheck::Mode::ChangedUse)
    } else if ctx.cfg.update.newuse {
        Some(usecheck::Mode::NewUse)
    } else {
        None
    };
    // Portage's USE comparison runs beside port's own checks
    let check = mode.map(|m| {
        let exec = ctx.exec.clone();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            (usecheck::run(&exec, m, usecheck::workers()), t.elapsed())
        })
    });
    let (installed, iuse) = vdb::scan_with_iuse(&ctx.cfg.paths.vdb);
    let world = read_world(ctx).unwrap_or_default();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let checked = check.map(|h| h.join().unwrap_or_else(|_| (Err("crashed".into()), std::time::Duration::ZERO)));
    let rebuilds = match &checked {
        Some((Ok(r), _)) => Some(r.rebuilds.as_slice()),
        _ => None,
    };
    // without Portage's answer, port compares IUSE itself (enabled flags are not computed)
    let fallback = rebuilds.is_none() && mode == Some(usecheck::Mode::NewUse);
    let mut targets = crate::index::update_targets(&l, &installed, &world, fallback.then_some(&iuse));
    add_rebuilds(&mut targets, &installed, rebuilds.unwrap_or_default());
    println!("Checked {} installed packages against port's index in {ms:.0} ms: {} for Portage to update.", installed.len(), targets.len());
    match &checked {
        Some((Ok(r), took)) => {
            let gone = r.installed.saturating_sub(r.compared + r.failed);
            println!("USE flags: Portage compared {} installed packages in {:.1} s ({} to rebuild; {gone} no longer in a repository).", r.compared, took.as_secs_f64(), r.rebuilds.len());
            if r.failed > 0 {
                println!("  {} could not be compared, e.g. {}", r.failed, r.errors.first().map_or("", String::as_str));
            }
        }
        Some((Err(e), _)) if fallback => println!("USE flags: Portage's comparison did not run ({e}); IUSE changes compared by port, changed USE settings are not."),
        Some((Err(e), _)) => println!("USE flags: Portage's comparison did not run ({e}); changed USE settings are not covered."),
        None => {}
    }
    for line in target_lines(&targets) {
        println!("{line}");
    }
    for line in repo_lines(&l.header, &installed) {
        println!("{line}");
    }
    if targets.is_empty() {
        if !a.pretend {
            fast_note(ctx);
        }
        return Ok(0);
    }
    let opts = update::UpdateOptions { pretend: a.pretend, no_clean: true, with_bdeps: a.with_bdeps, binpkg: a.bin.resolve(ctx.cfg.binpkg.mode), skip_sync: true };
    let atoms: Vec<String> = targets.into_iter().map(|t| t.atom).collect();
    let jobs = update::Jobs::here();
    let smart = !a.pretend && ctx.cfg.behavior.autounmask;
    let build = || {
        let wf = update::build_fast(&ctx.cfg, &opts, &atoms, jobs);
        if smart {
            autounmask::SUGGEST_ONLY.iter().fold(wf, |wf, arg| wf.with_arg(update::FAST, arg))
        } else {
            wf
        }
    };
    let code = run_with_autounmask(ctx, &build, smart, p)?.code;
    if !a.pretend {
        fast_note(ctx);
    }
    Ok(code)
}
