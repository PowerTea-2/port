//! Phase 3 commands: `resume`, `fetch`, `overlay`, `use`, `cpuflags`. Each one previews with
//! `--dry-run`, records what it did in the action journal (`port history`), and changes
//! /etc/portage only through the marked, journaled, revertible blocks (`port use`).
use crate::backend::optional::require_tool;
use crate::backend::vdb;
use crate::commands::{dry_run, now_secs, portage_dir, record_added, resolve, run_with_autounmask, yes, Ctx};
use crate::errors::PortError;
use crate::resolver::selection::Prompter;
use crate::runner::permissions::require_root;
use crate::workflow::config_journal::Mode;
use crate::workflow::{actions, autounmask, CommandStep, RunMode, Workflow};
use anyhow::Result;
use std::path::{Path, PathBuf};

fn state_dir(ctx: &Ctx) -> PathBuf {
    ctx.cfg.paths.state_dir_or_default()
}

/// One line in the action journal (best effort: a read-only state dir never fails the command).
pub fn record(ctx: &Ctx, command: &str, detail: &str, exit: i32) {
    let a = actions::Action { ts: now_secs(), command: command.into(), detail: detail.into(), exit, dry_run: dry_run() };
    if let Err(e) = actions::append(&actions::path_in(&state_dir(ctx)), &a) {
        eprintln!("port: note: could not record the action ({e})");
    }
}

fn wf(name: &str, invocation: &str, steps: Vec<CommandStep>, ctx: &Ctx) -> Workflow {
    Workflow { name: name.into(), invocation: invocation.into(), steps, stop_on_failure: ctx.cfg.behavior.stop_on_failure }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

// ---------------------------------------------------------------------------------------------
// resume

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResumeList {
    /// Remaining packages in merge order (cpv); the first one is where the run stopped.
    pub items: Vec<String>,
    /// Command-line atoms of the interrupted run (`favorites`).
    pub favorites: Vec<String>,
}

/// Portage's resume list from mtimedb (JSON): `resume.mergelist` = [[type, root, cpv, action], ...].
pub fn read_resume(mtimedb: &Path) -> Option<ResumeList> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(mtimedb).ok()?).ok()?;
    let r = v.get("resume")?;
    let items: Vec<String> = r
        .get("mergelist")?
        .as_array()?
        .iter()
        .filter_map(|e| e.as_array()?.get(2)?.as_str().map(String::from))
        .collect();
    let favorites = r.get("favorites").and_then(|f| f.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    (!items.is_empty()).then_some(ResumeList { items, favorites })
}

/// The last package emerge started but did not complete, from the end of emerge.log.
pub fn last_unfinished(emerge_log: &Path) -> Option<String> {
    let len = std::fs::metadata(emerge_log).ok()?.len();
    let (text, _) = crate::backend::emergelog::read_since(emerge_log, len.saturating_sub(512 * 1024)).ok()?;
    let mut open: Option<String> = None;
    for l in text.lines() {
        let rest = l.split_once(':').map(|x| x.1.trim_start()).unwrap_or("");
        let pkg = |r: &str| r.split_once(") ").and_then(|(_, p)| p.split_whitespace().next()).map(String::from);
        if let Some(p) = rest.strip_prefix(">>> emerge (").and_then(pkg) {
            open = Some(p);
        } else if rest.starts_with("::: completed emerge (") {
            open = None;
        }
    }
    open
}

pub fn cmd_resume(ctx: &Ctx, skipfirst: bool, list_only: bool, p: &mut dyn Prompter) -> Result<i32> {
    let Some(list) = read_resume(&ctx.cfg.paths.mtimedb) else {
        if crate::jsonout::on() {
            crate::jsonout::emit(&serde_json::json!({ "items": [], "failed": null }));
        } else {
            println!("Nothing to resume: the last emerge run left no unfinished packages.");
        }
        return Ok(0);
    };
    let failed = last_unfinished(&ctx.cfg.paths.emerge_log);
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "items": list.items, "favorites": list.favorites, "failed": failed }));
        return Ok(0);
    }
    println!("An interrupted emerge left {} package(s) to merge{}:", list.items.len(), if list.favorites.is_empty() { String::new() } else { format!(" (asked for: {})", list.favorites.join(" ")) });
    for (i, c) in list.items.iter().take(15).enumerate() {
        println!("  {:>2}. {c}{}", i + 1, if i == 0 { "   <- next; this is where it stopped" } else { "" });
    }
    if list.items.len() > 15 {
        println!("  ... and {} more", list.items.len() - 15);
    }
    if let Some(f) = &failed {
        println!("Last package started and not finished (emerge.log): {f}");
    }
    if list_only {
        return Ok(0);
    }
    let resume = s(&["--resume", "--ask"]);
    let skip = s(&["--resume", "--skipfirst", "--ask"]);
    let choice = if skipfirst {
        2
    } else {
        println!("\n  1  try again from {}:      emerge {}", list.items[0], resume.join(" "));
        println!("  2  skip {} and go on:  emerge {}", list.items[0], skip.join(" "));
        match p.ask("Choose 1 or 2 (Enter cancels): ")?.unwrap_or_default().trim() {
            "1" => 1,
            "2" => 2,
            _ => {
                println!("Nothing was run.");
                record(ctx, "resume", "declined", crate::exitcode::CANCELLED);
                return Ok(crate::exitcode::CANCELLED);
            }
        }
    };
    let args = if choice == 1 { resume } else { skip };
    if !dry_run() {
        require_root(ctx.euid, "resume", if choice == 2 { "resume --skipfirst" } else { "resume" })?;
    }
    let build = || wf("Resume", if choice == 2 { "resume --skipfirst" } else { "resume" }, vec![CommandStep::new("Resume emerge", "emerge", args.clone()).root().mode(RunMode::Progress)], ctx);
    let code = run_with_autounmask(ctx, &build, false, p)?.code;
    record(ctx, "resume", &format!("{} ({} left, next {})", args.join(" "), list.items.len(), list.items[0]), code);
    Ok(code)
}

// ---------------------------------------------------------------------------------------------
// fetch

/// Environment that makes a build fail instead of downloading anything.
pub fn offline_env() -> Vec<(String, String)> {
    vec![("FETCHCOMMAND".into(), "/bin/false".into()), ("RESUMECOMMAND".into(), "/bin/false".into())]
}

pub fn fetch_workflow(ctx: &Ctx, atoms: &[String], world: bool, build: bool) -> Workflow {
    let cfg = &ctx.cfg;
    let mut fetch = s(&["--fetchonly"]);
    fetch.extend(autounmask::SUGGEST_ONLY.iter().map(|x| x.to_string()));
    let target: Vec<String> = if world {
        let mut a = s(&["--update", "--deep"]);
        a.push(if cfg.update.changed_use { "--changed-use".into() } else { "--newuse".into() });
        if cfg.update.with_bdeps {
            a.push("--with-bdeps=y".into());
        }
        a.push("@world".into());
        a
    } else {
        atoms.to_vec()
    };
    fetch.extend(target.iter().cloned());
    let mut steps = vec![CommandStep::new("Fetch sources", "emerge", fetch).root()];
    if build {
        let mut b = s(&["--ask", "--verbose"]);
        if cfg.output.quiet_build {
            b.push("--quiet-build=y".into());
        }
        b.extend(target);
        steps.push(
            CommandStep::new("Build offline", "emerge", b)
                .root()
                .after("Fetch sources")
                .mode(RunMode::Progress)
                .env(offline_env())
                .note("Building with downloads disabled (FETCHCOMMAND=/bin/false): everything needed was fetched first."),
        );
    }
    let what = if world { "@world".to_string() } else { atoms.join(" ") };
    wf(if build { "Fetch, then build offline" } else { "Fetch" }, &format!("fetch {}{what}", if build { "--build " } else { "" }), steps, ctx)
}

pub fn cmd_fetch(ctx: &Ctx, packages: &[String], world: bool, build: bool, p: &mut dyn Prompter) -> Result<i32> {
    if !world && packages.is_empty() {
        anyhow::bail!("give packages to fetch, or --world for everything an @world update would build");
    }
    let invocation = if world { "fetch --world".to_string() } else { format!("fetch {}", packages.join(" ")) };
    if !dry_run() {
        require_root(ctx.euid, "fetch", &invocation)?;
    }
    let atoms = if world { Vec::new() } else { resolve(ctx, packages, false, p)? };
    let w = || fetch_workflow(ctx, &atoms, world, build);
    let code = run_with_autounmask(ctx, &w, ctx.cfg.behavior.autounmask, p)?.code;
    record(ctx, if build { "fetch --build" } else { "fetch" }, &if world { "@world".into() } else { atoms.join(" ") }, code);
    Ok(code)
}

/// This binary's path for a unit or cron line; `/usr/bin/port` when it cannot be told.
pub fn port_path() -> String {
    std::env::current_exe().ok().and_then(|p| p.to_str().map(String::from)).unwrap_or_else(|| "/usr/bin/port".into())
}

/// A nightly "sync, then download what the next @world update needs" as text to copy. port writes no
/// units: where they go and when they run is the admin's call. The morning `port update` then skips the
/// fresh sync and builds from the downloaded sources.
pub fn fetch_schedule(port: &str) -> String {
    format!(
        "# Nightly: sync, then download the sources the next @world update needs (nothing is built).
# port writes none of this; copy what you use, as root.

# --- systemd: /etc/systemd/system/port-fetch.service
[Unit]
Description=port: sync and download sources for the next update
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
Nice=19
IOSchedulingClass=idle
# a failed sync still downloads for the current tree
ExecStart=-{port} --no-tui sync
ExecStart={port} --no-tui fetch --world

# --- systemd: /etc/systemd/system/port-fetch.timer
[Unit]
Description=port: nightly sync and download

[Timer]
OnCalendar=*-*-* 03:00
RandomizedDelaySec=30min
Persistent=true

[Install]
WantedBy=timers.target

# enable:  systemctl daemon-reload && systemctl enable --now port-fetch.timer
# remove:  systemctl disable --now port-fetch.timer; rm /etc/systemd/system/port-fetch.{{service,timer}}

# --- OpenRC / cron instead: crontab -e (as root), one line
0 3 * * * {port} --no-tui sync </dev/null >/dev/null 2>&1; {port} --no-tui fetch --world </dev/null >/dev/null 2>&1
"
    )
}

// ---------------------------------------------------------------------------------------------
// rollback

/// One build of a package in PKGDIR's `Packages` index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub cpv: String,
    pub version: String,
    pub build_time: u64,
    pub size: u64,
}

/// Builds of `cp` listed in `<pkgdir>/Packages` (Portage's own index), one per version (its newest
/// build), newest build first.
pub fn binpkg_builds(pkgdir: &Path, cp: &str) -> Vec<Build> {
    let text = std::fs::read_to_string(pkgdir.join("Packages")).unwrap_or_default();
    let mut out: Vec<Build> = Vec::new();
    for block in text.split("\n\n") {
        let get = |k: &str| block.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix(": ")).map(str::trim));
        let Some(cpv) = get("CPV") else { continue };
        let Some((pcp, version)) = vdb::split_pf(cpv) else { continue };
        if pcp != cp {
            continue;
        }
        let b = Build { cpv: cpv.to_string(), version, build_time: get("BUILD_TIME").and_then(|t| t.parse().ok()).unwrap_or(0), size: get("SIZE").and_then(|t| t.parse().ok()).unwrap_or(0) };
        match out.iter_mut().find(|o| o.version == b.version) {
            Some(o) if o.build_time < b.build_time => *o = b,
            Some(_) => {}
            None => out.push(b),
        }
    }
    out.sort_by_key(|b| std::cmp::Reverse(b.build_time));
    out
}

/// PKGDIR from `portageq envvar PKGDIR`; Portage's default when it cannot be asked.
pub fn pkgdir(ctx: &Ctx) -> PathBuf {
    ctx.exec
        .capture("portageq", &["envvar".into(), "PKGDIR".into()])
        .ok()
        .filter(|r| r.outcome.success())
        .map(|r| r.stdout.trim().to_string())
        .filter(|s| s.starts_with('/'))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/cache/binpkgs"))
}

/// Reinstalls an earlier (or any other) version of an installed package from a binary package
/// Portage kept in PKGDIR. Nothing is compiled; @world is not changed; nothing is masked.
pub fn cmd_rollback(ctx: &Ctx, package: &str, p: &mut dyn Prompter) -> Result<i32> {
    let installed: Vec<vdb::InstalledPkg> = vdb::scan_names(&ctx.cfg.paths.vdb).into_iter().filter(|i| if package.contains('/') { i.atom() == package } else { i.name == package }).collect();
    let mut cps: Vec<String> = installed.iter().map(|i| i.atom()).collect();
    cps.dedup();
    let cp = match cps.as_slice() {
        [] => return Err(PortError::Precondition(format!("{package} is not installed (rollback goes back from an installed version)")).into()),
        [one] => one.clone(),
        many => return Err(PortError::Precondition(format!("{package} is ambiguous: {}; give category/name", many.join(", "))).into()),
    };
    let have: Vec<&str> = installed.iter().map(|i| i.version.as_str()).collect();
    let dir = pkgdir(ctx);
    let builds: Vec<Build> = binpkg_builds(&dir, &cp).into_iter().filter(|b| !have.contains(&b.version.as_str())).collect();
    if builds.is_empty() {
        println!(
            "No other version of {cp} in {} (installed: {}).\nPortage keeps one per build with FEATURES=\"buildpkg\" (older versions too with binpkg-multi-instance, the default).",
            dir.display(),
            have.join(", ")
        );
        return Ok(1);
    }
    println!("{cp}: installed {}. Binary packages in {}:", have.join(", "), dir.display());
    for (i, b) in builds.iter().enumerate() {
        let (y, mo, d, ..) = crate::runner::logging::civil_from_epoch(b.build_time);
        println!("  {:>2}. {:<20} built {y:04}-{mo:02}-{d:02}  {}", i + 1, b.version, crate::workflow::clean_report::human(b.size));
    }
    let sel = p.ask("Install which? (number; Enter cancels): ")?.unwrap_or_default();
    let Some(b) = sel.trim().parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| builds.get(i)) else {
        println!("Nothing installed.");
        return Ok(0);
    };
    if !dry_run() {
        require_root(ctx.euid, "rollback", &format!("rollback {cp}"))?;
    }
    let wf = Workflow {
        name: format!("Roll back {cp}"),
        invocation: format!("rollback {cp}"),
        steps: vec![CommandStep::new(&format!("Install {} from its binary package", b.cpv), "emerge", s(&["--ask", "--verbose", "--usepkgonly", "--oneshot", &format!("={}", b.cpv)]))
            .root()
            .mode(RunMode::Progress)
            .note("--usepkgonly: nothing is compiled; --oneshot: @world is not changed.")],
        stop_on_failure: true,
    };
    let code = crate::commands::run_workflow(ctx, &wf)?;
    record(ctx, "rollback", &b.cpv, code);
    if code == 0 && !dry_run() {
        println!("Installed {}. The next update upgrades it again; to stay on it, add this line with `sudo port edit package.mask`:\n  >{}", b.cpv, b.cpv);
    }
    Ok(code)
}

// ---------------------------------------------------------------------------------------------
// overlay

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Repo {
    pub name: String,
    pub location: String,
    pub sync_type: String,
    pub sync_uri: String,
    /// Installed packages that came from this repository.
    pub installed: usize,
}

/// Repositories configured in repos.conf (file or directory, INI sections), read directly.
pub fn configured_repos(portage_dir: &Path, repos_dir: &Path) -> Vec<Repo> {
    let rc = portage_dir.join("repos.conf");
    let mut files: Vec<PathBuf> = if rc.is_dir() { std::fs::read_dir(&rc).into_iter().flatten().flatten().map(|e| e.path()).collect() } else { vec![rc] };
    files.sort();
    let mut out: Vec<Repo> = Vec::new();
    for f in files {
        let mut cur: Option<usize> = None;
        for l in std::fs::read_to_string(&f).unwrap_or_default().lines() {
            let l = l.split('#').next().unwrap_or("").trim();
            if let Some(name) = l.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                if name == "DEFAULT" {
                    cur = None;
                    continue;
                }
                cur = Some(match out.iter().position(|r| r.name == name) {
                    Some(i) => i,
                    None => {
                        out.push(Repo { name: name.into(), location: String::new(), sync_type: String::new(), sync_uri: String::new(), installed: 0 });
                        out.len() - 1
                    }
                });
            } else if let (Some(i), Some((k, v))) = (cur, l.split_once('=')) {
                let v = v.trim().to_string();
                match k.trim() {
                    "location" => out[i].location = v,
                    "sync-type" => out[i].sync_type = v,
                    "sync-uri" => out[i].sync_uri = v,
                    _ => {}
                }
            }
        }
    }
    // The Gentoo tree is configured by Portage's own defaults when repos.conf does not mention it.
    if !out.iter().any(|r| r.name == "gentoo") && repos_dir.join("gentoo").is_dir() {
        out.insert(0, Repo { name: "gentoo".into(), location: repos_dir.join("gentoo").display().to_string(), sync_type: "default".into(), sync_uri: String::new(), installed: 0 });
    }
    out
}

pub fn cmd_overlay_list(ctx: &Ctx, available: bool, query: Option<&str>) -> Result<i32> {
    if available {
        require_tool(&ctx.exec, "eselect", "Listing available overlays needs app-eselect/eselect-repository.")?;
        let r = ctx.exec.capture("eselect", &s(&["repository", "list"]))?;
        if !r.outcome.success() {
            return Err(PortError::Precondition("`eselect repository list` failed: install app-eselect/eselect-repository".into()).into());
        }
        let q = query.map(str::to_lowercase);
        for l in r.stdout.lines().filter(|l| q.as_deref().is_none_or(|q| l.to_lowercase().contains(q))) {
            println!("{l}");
        }
        println!("\nEnable one with:  sudo port overlay enable <name>");
        return Ok(0);
    }
    let mut repos = configured_repos(&portage_dir(ctx), &ctx.cfg.paths.repos_dir);
    for p in vdb::scan(&ctx.cfg.paths.vdb) {
        if let Some(r) = repos.iter_mut().find(|r| r.name == p.repo) {
            r.installed += 1;
        }
    }
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "repositories": repos }));
        return Ok(0);
    }
    println!("{:<20} {:>9}  {:<10} location", "repository", "installed", "sync");
    for r in &repos {
        println!("{:<20} {:>9}  {:<10} {}", r.name, r.installed, r.sync_type, r.location);
    }
    println!("\nMore: port overlay list --available [word]   ·   sudo port overlay enable|disable <name>");
    Ok(0)
}

fn check_repo_names(names: &[String]) -> Result<(), PortError> {
    match names.iter().find(|n| !crate::resolver::validate::repo_name_ok(n)) {
        Some(n) => Err(PortError::Selection(format!("'{n}' is not a repository name (letters, digits, _ and -; not starting with -)"))),
        None => Ok(()),
    }
}

pub fn cmd_overlay_enable(ctx: &Ctx, names: &[String], p: &mut dyn Prompter) -> Result<i32> {
    check_repo_names(names)?;
    if !dry_run() {
        require_root(ctx.euid, "overlay enable", &format!("overlay enable {}", names.join(" ")))?;
    }
    require_tool(&ctx.exec, "eselect", "Enabling overlays needs app-eselect/eselect-repository.")?;
    let mut steps = Vec::new();
    for n in names {
        steps.push(CommandStep::new(&format!("Enable {n}"), "eselect", s(&["repository", "enable", n])).root());
        let sync = if ctx.exec.which("emaint").is_some() { ("emaint", s(&["sync", "-r", n])) } else { ("emerge", vec!["--sync".into(), n.clone()]) };
        steps.push(CommandStep::new(&format!("Sync {n}"), sync.0, sync.1).root().after(&format!("Enable {n}")).mode(RunMode::Summarized));
    }
    if ctx.cfg.update.eix_update {
        steps.push(CommandStep::new("Refresh eix index", "eix-update", vec![]).root().optional().mode(RunMode::Summarized));
    }
    let code = crate::commands::run_workflow(ctx, &wf("Enable overlay", &format!("overlay enable {}", names.join(" ")), steps, ctx))?;
    let _ = p;
    record(ctx, "overlay enable", &names.join(" "), code);
    if code == 0 && !dry_run() {
        println!("Packages from it: port search <word>   ·   undo: sudo port overlay disable {}", names.join(" "));
    }
    Ok(code)
}

pub fn cmd_overlay_disable(ctx: &Ctx, names: &[String], remove: bool, p: &mut dyn Prompter) -> Result<i32> {
    check_repo_names(names)?;
    let verb = if remove { "remove" } else { "disable" };
    if !dry_run() {
        require_root(ctx.euid, "overlay disable", &format!("overlay disable {}{}", if remove { "--remove " } else { "" }, names.join(" ")))?;
    }
    require_tool(&ctx.exec, "eselect", "Disabling overlays needs app-eselect/eselect-repository.")?;
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let from: Vec<String> = installed.iter().filter(|p| names.contains(&p.repo)).map(|p| format!("{}-{}::{}", p.atom(), p.version, p.repo)).collect();
    if !from.is_empty() {
        println!("Installed from {}:", names.join(", "));
        for f in &from {
            println!("  {f}");
        }
        println!("They stay installed, but cannot be updated or rebuilt from there afterwards; the next @world update may replace them with another repository's version or report them.");
        if !dry_run() && !yes(p, &format!("{} {} anyway? [y/N] ", if remove { "Remove" } else { "Disable" }, names.join(", ")))? {
            record(ctx, &format!("overlay {verb}"), &names.join(" "), crate::exitcode::CANCELLED);
            println!("Nothing was changed.");
            return Ok(crate::exitcode::CANCELLED);
        }
    }
    let mut args = vec!["repository".to_string(), verb.to_string()];
    args.extend(names.iter().cloned());
    let note = if remove { "removes the repository and deletes its files" } else { "keeps its files; enable it again any time" };
    let step = CommandStep::new(&format!("{} {}", if remove { "Remove" } else { "Disable" }, names.join(", ")), "eselect", args).root().note(note);
    let code = crate::commands::run_workflow(ctx, &wf("Disable overlay", &format!("overlay disable {}", names.join(" ")), vec![step], ctx))?;
    record(ctx, &format!("overlay {verb}"), &names.join(" "), code);
    Ok(code)
}

// ---------------------------------------------------------------------------------------------
// use

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Flag {
    pub name: String,
    /// The ebuild's default (`+flag` in IUSE).
    pub default_on: bool,
    /// Enabled in the installed build (None when not installed).
    pub installed_on: Option<bool>,
    /// Not installed: what a build would use, from the ebuild default, your global USE and
    /// package.use (approximate: profile use.force/use.mask and package.use are not applied).
    pub would_on: Option<bool>,
    /// What /etc/portage/package.use says for this package (`+` / `-`), if anything.
    pub configured: Option<bool>,
    pub description: String,
}

/// `<flag name="x">text</flag>` from a package's metadata.xml (inner tags dropped).
pub fn local_flag_descriptions(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<flag") {
        rest = &rest[i..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[..gt];
        let name = tag.split("name=\"").nth(1).and_then(|x| x.split('"').next()).unwrap_or("").to_string();
        let body_start = gt + 1;
        let Some(end) = rest.find("</flag>") else { break };
        let mut text = String::new();
        let mut in_tag = false;
        for ch in rest[body_start..end].chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        if !name.is_empty() {
            out.push((name, text.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
        rest = &rest[end + 7..];
    }
    out
}

/// `flag - description` lines of profiles/use.desc.
pub fn global_flag_description(use_desc: &str, flag: &str) -> Option<String> {
    use_desc.lines().find_map(|l| l.strip_prefix(flag).and_then(|r| r.strip_prefix(" - ")).map(|d| d.trim().to_string()))
}

/// The flags of `cp`: from the installed build (vdb IUSE/USE), else from eix (newest version).
pub fn flags_of(ctx: &Ctx, cp: &str) -> Result<(Vec<Flag>, bool)> {
    let inst: Vec<PathBuf> = vdb::instances(&ctx.cfg.paths.vdb)
        .into_iter()
        .filter(|(cpv, _)| cpv.split_once('/').and_then(|(c, pf)| vdb::split_pf(pf).map(|(n, _)| format!("{c}/{n}"))).as_deref() == Some(cp))
        .map(|(_, d)| d)
        .collect();
    #[allow(clippy::type_complexity)]
    let (iuse, on, global_use): (Vec<String>, Option<Vec<String>>, Option<Vec<String>>) = match inst.last() {
        Some(d) => (
            vdb::read_var(d, "IUSE").unwrap_or_default().split_whitespace().map(String::from).collect(),
            Some(vdb::read_var(d, "USE").unwrap_or_default().split_whitespace().map(String::from).collect()),
            None,
        ),
        None => {
            if ctx.exec.which("eix").is_none() {
                return Err(PortError::Precondition(format!("{cp} is not installed, and app-portage/eix is needed to read its USE flags")).into());
            }
            use crate::resolver::{PackageSource, SearchMode};
            use crate::scheduler::{run_all, Class, Job};
            // The eix lookup and the global USE (portageq, ~170 ms of Python start-up) run together.
            enum Got {
                Eix(Result<Vec<crate::backend::eix::Candidate>, PortError>),
                Use(Option<Vec<String>>),
            }
            let mut got = run_all(vec![
                Job::new("eix", Class::ReadOnly, || Got::Eix(crate::resolver::eix::EixSource { exec: &ctx.exec }.search(cp, SearchMode::Atom))),
                Job::new("portageq USE", Class::ReadOnly, || {
                    Got::Use(crate::backend::portageq::envvars(&ctx.exec, &["USE"]).ok().and_then(|m| m.get("USE").map(|u| u.split_whitespace().map(String::from).collect())))
                }),
            ])
            .into_iter();
            let (Some(Got::Eix(c)), Some(Got::Use(g))) = (got.next(), got.next()) else {
                return Err(PortError::Precondition("internal: lookups out of order".into()).into());
            };
            let c = c?;
            let v = c.iter().find(|c| c.atom() == cp).and_then(|c| c.best_version().cloned()).ok_or_else(|| PortError::NoMatch(cp.to_string()))?;
            (v.iuse, None, g)
        }
    };
    let roots = autounmask::repo_roots(&portage_dir(ctx), &ctx.cfg.paths.repos_dir);
    let local: Vec<(String, String)> = roots.iter().filter_map(|r| std::fs::read_to_string(r.join(cp).join("metadata.xml")).ok()).flat_map(|x| local_flag_descriptions(&x)).collect();
    let global = roots.iter().filter_map(|r| std::fs::read_to_string(r.join("profiles/use.desc")).ok()).collect::<Vec<_>>().join("\n");
    let configured = configured_flags(&portage_dir(ctx), cp);
    let mut flags: Vec<Flag> = iuse
        .iter()
        .map(|f| {
            let name = f.trim_start_matches(['+', '-']).to_string();
            let description = local.iter().find(|(n, _)| *n == name).map(|(_, d)| d.clone()).or_else(|| global_flag_description(&global, &name)).unwrap_or_default();
            let configured_v = configured.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| *v);
            let would_on = global_use.as_ref().map(|g| {
                let mut v = f.starts_with('+');
                if g.contains(&name) {
                    v = true;
                }
                if g.iter().any(|x| x.strip_prefix('-') == Some(name.as_str())) {
                    v = false;
                }
                configured_v.unwrap_or(v)
            });
            Flag {
                default_on: f.starts_with('+'),
                installed_on: on.as_ref().map(|u| u.contains(&name)),
                would_on,
                configured: configured_v,
                description,
                name,
            }
        })
        .collect();
    flags.sort_by(|a, b| a.name.cmp(&b.name));
    flags.dedup_by(|a, b| a.name == b.name);
    Ok((flags, !inst.is_empty()))
}

/// Flags set for `cp` in package.use (in file order; later lines win), from every file.
pub fn configured_flags(portage_dir: &Path, cp: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for e in autounmask::existing_entries(portage_dir, autounmask::Kind::Use) {
        let mut it = e.split_whitespace();
        let Some(atom) = it.next() else { continue };
        let matches = atom == cp || atom == "*/*" || autounmask::parse_atom(atom).is_some_and(|a| a.cp == cp);
        if matches {
            for t in it.filter(|t| !t.ends_with(':')) {
                let (name, on) = match t.strip_prefix('-') {
                    Some(n) => (n, false),
                    None => (t.trim_start_matches('+'), true),
                };
                out.push((name.to_string(), on));
            }
        }
    }
    out
}

/// Parses `+a -b c` into (flag, on); `c` means on.
pub fn parse_changes(changes: &[String]) -> Result<Vec<(String, bool)>, PortError> {
    changes
        .iter()
        .map(|c| {
            let (name, on) = match c.strip_prefix('-') {
                Some(n) => (n, false),
                None => (c.trim_start_matches('+'), true),
            };
            if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_alphanumeric() || "_-+@.".contains(ch)) {
                return Err(PortError::Selection(format!("'{c}' is not a USE flag (use +flag or -flag)")));
            }
            Ok((name.to_string(), on))
        })
        .collect()
}

pub fn cmd_use(ctx: &Ctx, package: &str, changes: &[String], force: bool, p: &mut dyn Prompter) -> Result<i32> {
    let atom = resolve(ctx, &[package.to_string()], false, p)?.remove(0);
    let cp = autounmask::parse_atom(&atom).map(|a| a.cp).unwrap_or(atom.clone());
    let (flags, installed) = flags_of(ctx, &cp)?;
    if changes.is_empty() {
        if crate::jsonout::on() {
            crate::jsonout::emit(&serde_json::json!({ "package": cp, "installed": installed, "flags": flags }));
            return Ok(0);
        }
        let approx = !installed && flags.iter().any(|f| f.would_on.is_some());
        println!(
            "USE flags of {cp}{}:",
            if installed { " (as in the installed build)" } else if approx { " (not installed: what a build would use now)" } else { " (not installed: ebuild defaults only)" }
        );
        println!("  {:<6} {:<28} {:<8} description", if installed { "now" } else { "would" }, "flag", "set by you");
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        for f in &flags {
            let state = match (f.installed_on, f.would_on) {
                (Some(true), _) | (None, Some(true)) => "+",
                (Some(false), _) | (None, Some(false)) => "-",
                (None, None) if f.default_on => "+",
                (None, None) => "-",
            };
            let conf = match f.configured {
                Some(true) => "+",
                Some(false) => "-",
                None => "",
            };
            writeln!(out, "  {state:<6} {:<28} {conf:<8} {}", f.name, f.description)?;
        }
        out.flush()?;
        drop(out);
        if approx {
            println!("\n  'would' combines the ebuild defaults, your global USE and package.use; profile-forced or masked flags are not shown. `emerge -pv {cp}` is exact.");
        }
        println!("\nChange: sudo port use {cp} +flag -flag   (written in a marked package.use block; undo with port autounmask revert)");
        return Ok(0);
    }
    let wanted = parse_changes(changes)?;
    let unknown: Vec<&str> = wanted.iter().filter(|(n, _)| !flags.iter().any(|f| f.name == *n)).map(|(n, _)| n.as_str()).collect();
    if !unknown.is_empty() && !force {
        return Err(PortError::Selection(format!("{cp} has no USE flag {}: see `port use {cp}` (or --force)", unknown.join(", "))).into());
    }
    if !dry_run() {
        require_root(ctx.euid, "use", &format!("use {cp} {}", changes.join(" ")))?;
    }
    let tokens: Vec<String> = wanted.iter().map(|(n, on)| if *on { n.clone() } else { format!("-{n}") }).collect();
    let entry = format!("{cp} {}", tokens.join(" "));
    let change = autounmask::Change { kind: autounmask::Kind::Use, comments: vec![format!("# port use: {}", tokens.join(" "))], entry };
    let pd = portage_dir(ctx);
    let plans = autounmask::plan(&pd, std::slice::from_ref(&change));
    if plans.is_empty() {
        println!("Already configured: {cp} {}", tokens.join(" "));
        record(ctx, "use", &format!("{cp} {} (already set)", tokens.join(" ")), 0);
        return Ok(0);
    }
    print!("{}", autounmask::render(&plans));
    // A user line in a file read after port's block would override it; say so.
    for (n, on) in &wanted {
        if let Some(f) = flags.iter().find(|f| f.name == *n) {
            if f.configured.is_some_and(|c| c != *on) {
                println!("  ! {n}: package.use already sets the opposite for {cp}; the line read last wins (files in package.use/ are read in name order).");
            }
        }
    }
    if dry_run() {
        println!("Dry run: nothing was written.");
        record(ctx, "use", &format!("{cp} {}", tokens.join(" ")), 0);
        return Ok(0);
    }
    if !yes(p, "Write this to package.use? [y/N] ")? {
        println!("Nothing was changed.");
        record(ctx, "use", &format!("{cp} {}", tokens.join(" ")), crate::exitcode::CANCELLED);
        return Ok(crate::exitcode::CANCELLED);
    }
    let written = autounmask::apply(&plans, now_secs()).map_err(|e| anyhow::anyhow!("writing package.use: {e}"))?;
    record_added(ctx, &written, Mode::Persistent, p);
    let mut code = 0;
    if installed && yes(p, &format!("Rebuild {cp} now with the new flags? [y/N] "))? {
        let build = || wf("Rebuild with new USE", &format!("use {cp}"), vec![CommandStep::new(&format!("Rebuild {cp}"), "emerge", s(&["--ask", "--oneshot", "--newuse", "--verbose", &cp])).root().mode(RunMode::Progress)], ctx);
        code = run_with_autounmask(ctx, &build, ctx.cfg.behavior.autounmask, p)?.code;
    } else if installed {
        println!("Takes effect at the next rebuild:  sudo port update   (or emerge --ask --oneshot --newuse {cp})");
    }
    record(ctx, "use", &format!("{cp} {}", tokens.join(" ")), code);
    Ok(code)
}

// ---------------------------------------------------------------------------------------------
// cpuflags

/// `CPU_FLAGS_X86: aes avx ...` → ("CPU_FLAGS_X86", ["aes", "avx", ...]).
/// Newer versions print a ready package.use line: `*/* CPU_FLAGS_X86: aes avx ...`.
pub fn parse_cpuid2cpuflags(out: &str) -> Option<(String, Vec<String>)> {
    out.lines().find_map(|l| {
        let l = l.trim();
        let l = l.strip_prefix("*/*").map(str::trim_start).unwrap_or(l);
        let (name, flags) = l.split_once(':')?;
        let name = name.trim();
        name.starts_with("CPU_FLAGS_").then(|| (name.to_string(), flags.split_whitespace().map(String::from).collect()))
    })
}

pub fn cmd_cpuflags(ctx: &Ctx) -> Result<i32> {
    require_tool(&ctx.exec, "cpuid2cpuflags", "Install app-portage/cpuid2cpuflags.")?;
    let r = ctx.exec.capture("cpuid2cpuflags", &[])?;
    let Some((name, flags)) = parse_cpuid2cpuflags(&r.stdout) else {
        return Err(PortError::Parse(format!("unexpected cpuid2cpuflags output: {}", r.stdout.trim())).into());
    };
    let current: Option<Vec<String>> = crate::backend::portageq::envvars(&ctx.exec, &[name.as_str()]).ok().and_then(|m| m.get(&name).map(|v| v.split_whitespace().map(String::from).collect()));
    let add: Vec<&String> = flags.iter().filter(|f| current.as_ref().is_none_or(|c| !c.contains(f))).collect();
    let drop: Vec<&String> = current.iter().flatten().filter(|f| !flags.contains(f)).collect();
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "variable": name, "suggested": flags, "current": current, "missing": add, "extra": drop }));
        return Ok(0);
    }
    let line = format!("*/* {name}: {}", flags.join(" "));
    println!("Suggested by cpuid2cpuflags for this CPU:\n\n  {line}\n");
    match &current {
        None => println!("Current {name}: unknown (portageq unavailable)."),
        Some(_) if add.is_empty() && drop.is_empty() => println!("Your current {name} already matches. Nothing to do."),
        Some(c) => {
            println!("Current {name}: {}", if c.is_empty() { "(empty)".to_string() } else { c.join(" ") });
            if !add.is_empty() {
                println!("  not set yet: {}", add.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" "));
            }
            if !drop.is_empty() {
                println!("  set but not supported by this CPU: {}", drop.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" "));
            }
        }
    }
    let matches = current.is_some() && add.is_empty() && drop.is_empty();
    if !matches {
        println!("\nport does not edit make.conf or package.use for this. To apply it yourself:");
        println!("  echo '{line}' | sudo tee /etc/portage/package.use/00cpu-flags");
        println!("then rebuild what uses them:  sudo port update   (--newuse picks the change up)");
    }
    record(ctx, "cpuflags", &format!("{name}: {} suggested, {} missing", flags.len(), add.len()), 0);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mtimedb_resume_list() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("mtimedb");
        std::fs::write(&p, r#"{"resume": {"favorites": ["app-editors/vim"], "mergelist": [["ebuild", "/", "dev-libs/foo-1.2", "merge"], ["ebuild", "/", "app-editors/vim-9.1", "merge"]], "myopts": {"--ask": true}}, "updates": {}}"#).unwrap();
        let r = read_resume(&p).unwrap();
        assert_eq!(r.items, ["dev-libs/foo-1.2", "app-editors/vim-9.1"]);
        assert_eq!(r.favorites, ["app-editors/vim"]);
        std::fs::write(&p, r#"{"resume": {"mergelist": []}}"#).unwrap();
        assert!(read_resume(&p).is_none());
        std::fs::write(&p, r#"{"updates": {}}"#).unwrap();
        assert!(read_resume(&p).is_none());
    }

    #[test]
    fn unfinished_merge_from_emerge_log() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("emerge.log");
        std::fs::write(&p, "1:  >>> emerge (1 of 2) a/b-1 to /\n2:  ::: completed emerge (1 of 2) a/b-1 to /\n3:  >>> emerge (2 of 2) dev-libs/foo-1.2 to /\n4:  *** exiting unsuccessfully with status '1'.\n").unwrap();
        assert_eq!(last_unfinished(&p).as_deref(), Some("dev-libs/foo-1.2"));
        std::fs::write(&p, "1:  >>> emerge (1 of 1) a/b-1 to /\n2:  ::: completed emerge (1 of 1) a/b-1 to /\n").unwrap();
        assert!(last_unfinished(&p).is_none());
    }

    #[test]
    fn repos_conf_parsing() {
        let d = tempfile::tempdir().unwrap();
        let pd = d.path().join("portage");
        std::fs::create_dir_all(pd.join("repos.conf")).unwrap();
        std::fs::create_dir_all(d.path().join("repos/gentoo")).unwrap();
        std::fs::write(pd.join("repos.conf/eselect-repo.conf"), "# created by eselect-repo\n[guru]\nlocation = /var/db/repos/guru\nsync-type = git\nsync-uri = https://github.com/gentoo-mirror/guru.git\n\n[DEFAULT]\nmain-repo = gentoo\n").unwrap();
        let r = configured_repos(&pd, &d.path().join("repos"));
        assert_eq!(r.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["gentoo", "guru"]);
        assert_eq!((r[1].sync_type.as_str(), r[1].location.as_str()), ("git", "/var/db/repos/guru"));
    }

    #[test]
    fn use_flag_sources() {
        let xml = r#"<pkgmetadata><use><flag name="vim-pager">Install vimpager and vimmanpager links (see <pkg>app-text/vimpager</pkg>)</flag><flag name="terminal">Enable terminal</flag></use></pkgmetadata>"#;
        assert_eq!(local_flag_descriptions(xml), [("vim-pager".to_string(), "Install vimpager and vimmanpager links (see app-text/vimpager)".to_string()), ("terminal".into(), "Enable terminal".into())]);
        assert_eq!(global_flag_description("acl - Add support for Access Control Lists\nnls - Add Native Language Support\n", "nls").as_deref(), Some("Add Native Language Support"));
        assert_eq!(parse_changes(&["+a".into(), "-b".into(), "c".into()]).unwrap(), [("a".to_string(), true), ("b".into(), false), ("c".into(), true)]);
        assert!(parse_changes(&["+a b".into()]).is_err());
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("package.use")).unwrap();
        std::fs::write(d.path().join("package.use/mine"), "app-editors/vim -nls python\n*/* acl\nother/pkg nls\n").unwrap();
        assert_eq!(configured_flags(d.path(), "app-editors/vim"), [("nls".to_string(), false), ("python".into(), true), ("acl".into(), true)]);
    }

    #[test]
    fn cpuid2cpuflags_output() {
        let (n, f) = parse_cpuid2cpuflags("CPU_FLAGS_X86: aes avx avx2 f16c fma3 mmx mmxext pclmul popcnt rdrand sha sse sse2 sse3 sse4_1 sse4_2 sse4a ssse3\n").unwrap();
        assert_eq!(n, "CPU_FLAGS_X86");
        assert_eq!(f.len(), 18);
        assert_eq!(parse_cpuid2cpuflags("CPU_FLAGS_ARM: edsp neon thumb vfp vfpv3 v4 v5 v6 v7\n").unwrap().0, "CPU_FLAGS_ARM");
        assert!(parse_cpuid2cpuflags("garbage").is_none());
        // cpuid2cpuflags 14+ (real output, author's Ryzen 5 5500)
        let (n, f) = parse_cpuid2cpuflags("*/* CPU_FLAGS_X86: aes avx avx2 bmi1 bmi2 f16c fma3 mmx mmxext pclmul popcnt rdrand sha sse sse2 sse3 sse4_1 sse4_2 sse4a ssse3 vpclmulqdq\n").unwrap();
        assert_eq!((n.as_str(), f.len(), f[0].as_str()), ("CPU_FLAGS_X86", 21, "aes"));
    }
}
