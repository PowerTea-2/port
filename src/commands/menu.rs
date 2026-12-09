//! Menus: the plain numbered menu (`port`), the dashboard (`portui`), menu items and elevation.
use super::*;

pub(crate) fn words(p: &mut dyn Prompter, q: &str) -> Vec<String> {
    p.ask(q).ok().flatten().unwrap_or_default().split_whitespace().map(String::from).collect()
}

/// Asks which binary-package policy to use for this run; Enter keeps `current` (the config
/// default, or what was chosen with B in portui).
pub fn ask_binpkg(p: &mut dyn Prompter, current: BinpkgMode) -> Result<BinpkgMode> {
    // portui shows the policy on the dashboard and changes it with B before anything runs
    if crate::entry::frontend() == Frontend::Tui {
        return Ok(current);
    }
    p.say("Binary packages:");
    for (i, m) in BinpkgMode::ALL.iter().enumerate() {
        p.say(&format!("  {}. {}{}", i + 1, m.describe(), if *m == current { "   <- current" } else { "" }));
    }
    loop {
        let a = p.ask("Choose 1-5 (Enter keeps the current one): ")?.unwrap_or_default();
        let a = a.trim();
        if a.is_empty() {
            return Ok(current);
        }
        match a.parse::<usize>() {
            Ok(n) if (1..=BinpkgMode::ALL.len()).contains(&n) => return Ok(BinpkgMode::ALL[n - 1]),
            _ => p.say("Enter a number from 1 to 5, or press Enter."),
        }
    }
}

/// System maintenance: a numbered list of tools; several can be chosen at once ("1,4").
fn maintenance(ctx: &Ctx, p: &mut dyn Prompter) -> Result<i32> {
    const TOOLS: [&str; 21] = [
        "Dependency cleanup",
        "Preserved library rebuild",
        "Clean distfiles",
        "Health checks",
        "Sync repositories",
        "Rebuild an installed package (choose compiler flags)",
        "Resume an interrupted emerge",
        "Fetch sources first (optionally build offline)",
        "Clean old binary packages",
        "Clean build logs",
        "CPU flags for this machine",
        "Patches (list, add, remove)",
        "Autounmask entries (list, revert, tidy)",
        "Unread news",
        "Bug report (paste-ready)",
        "Doctor (environment check)",
        "Orphaned packages (what dependency cleanup would remove)",
        "Pending config updates (diffs, then dispatch-conf)",
        "Biggest installed packages",
        "Security advisories (then update the affected packages)",
        "Roll back a package (earlier binary package, no compiling)",
    ];
    p.say("System maintenance:");
    for (i, t) in TOOLS.iter().enumerate() {
        p.say(&format!("  {:>2}. {t}", i + 1));
    }
    let sel = p.ask("Select (e.g. 1 or 1,4; Enter returns): ")?.unwrap_or_default();
    if sel.trim().is_empty() {
        return Ok(0);
    }
    let ix = crate::resolver::selection::parse_selection(&sel, TOOLS.len(), false)?;
    let mut last = 0;
    for i in ix {
        last = match i {
            1 => cmd_clean(ctx, &CleanArgs::default())?,
            2 => cmd_clean(ctx, &CleanArgs { preserved: true, ..Default::default() })?,
            3 => {
                let deep = yes(p, "Deep clean (keep only files of installed versions)? [y/N] ")?;
                cmd_clean(ctx, &CleanArgs { distfiles: true, deep, ..Default::default() })?
            }
            4 => cmd_check(ctx, false)?,
            5 => {
                if yes(p, "Use fast version? [y/N] ")? { cmd_sync_fast(ctx, p)? } else { cmd_sync(ctx)? }
            }
            6 => match words(p, "Installed package to rebuild: ").first() {
                Some(q) => cmd_rebuild(ctx, q, Vec::new(), p)?,
                None => 0,
            },
            7 => crate::maint::cmd_resume(ctx, false, false, p)?,
            8 => {
                let w = words(p, "Packages to fetch (or 'world'; 'nightly' shows a timer to do it overnight): ");
                if w.is_empty() {
                    0
                } else if w == ["nightly"] {
                    p.say(&crate::maint::fetch_schedule(&crate::maint::port_path()));
                    0
                } else {
                    let world = w.len() == 1 && (w[0] == "world" || w[0] == "@world");
                    let build = yes(p, "Then build them with downloads disabled? [y/N] ")?;
                    crate::maint::cmd_fetch(ctx, if world { &[] } else { &w }, world, build, p)?
                }
            }
            9 => {
                let deep = yes(p, "Deep clean (keep only binaries of installed versions)? [y/N] ")?;
                cmd_clean(ctx, &CleanArgs { binpkgs: true, deep, ..Default::default() })?
            }
            10 => cmd_clean(ctx, &CleanArgs { logs: true, ..Default::default() })?,
            11 => crate::maint::cmd_cpuflags(ctx)?,
            12 => {
                crate::patches::cmd_patch_list(ctx)?;
                let w = words(p, "a <package> <file> to add, r <number> to remove, Enter returns: ");
                match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                    ["a", pkg, file] => crate::patches::cmd_patch_add(ctx, pkg, std::path::Path::new(file), false, p)?,
                    ["r", target] => crate::patches::cmd_patch_remove(ctx, target, p)?,
                    _ => 0,
                }
            }
            13 => {
                cmd_autounmask(ctx, &AutounmaskArgs { action: Some(crate::cli::AutounmaskAction::List), packages: vec![], revert: false, list: false, tidy: false }, p)?;
                let w = words(p, "r <number|package> to revert, t to tidy, Enter returns: ");
                let action = match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                    ["r", rest @ ..] if !rest.is_empty() => Some(crate::cli::AutounmaskAction::Revert { targets: rest.iter().map(|s| s.to_string()).collect(), all: false }),
                    ["t"] => Some(crate::cli::AutounmaskAction::Tidy),
                    _ => None,
                };
                match action {
                    Some(a) => cmd_autounmask(ctx, &AutounmaskArgs { action: Some(a), packages: vec![], revert: false, list: false, tidy: false }, p)?,
                    None => 0,
                }
            }
            14 => {
                let c = cmd_news(ctx)?;
                let unread = ctx.exec.capture("eselect", &["news".into(), "count".into(), "new".into()]).is_ok_and(|r| r.stdout.trim() != "0");
                if unread && yes(p, "Read them now (they are marked read)? [y/N] ")? { cmd_news_read(ctx)? } else { c }
            }
            15 => crate::extras::cmd_doctor_report(ctx, None)?,
            16 => crate::extras::cmd_doctor(ctx)?,
            17 => cmd_orphans(ctx)?,
            18 => crate::extras::cmd_etc(ctx, p)?,
            19 => cmd_size(ctx, 20)?,
            21 => match words(p, "Installed package to roll back: ").first() {
                Some(q) => crate::maint::cmd_rollback(ctx, q, p)?,
                None => 0,
            },
            _ => {
                let c = crate::extras::cmd_security(ctx, false)?;
                if c == 1 && ctx.euid == 0 && yes(p, "Update the affected packages now? [y/N] ")? { crate::extras::cmd_security(ctx, true)? } else { c }
            }
        };
        if last != 0 && ctx.cfg.behavior.stop_on_failure { break; }
    }
    Ok(last)
}

pub fn run_menu_item(ctx: &Ctx, item: MenuItem, p: &mut dyn Prompter, bin: BinpkgMode) -> Result<i32> {
    match item {
        MenuItem::Update => {
            let bin = ask_binpkg(p, bin)?;
            let fast = yes(p, "Use fast version (targeted update, parallel builds)? [y/N] ")?;
            let a = UpdateArgs { bin: BinpkgArgs { binpkg: Some(bin), binpkg_only: None }, fast, ..Default::default() };
            if fast { cmd_update_fast(ctx, &a, p) } else { cmd_update(ctx, &a) }
        }
        MenuItem::Install => {
            let w = words(p, "Packages to install (names or atoms): ");
            if w.is_empty() { return Ok(0); }
            let bin = ask_binpkg(p, bin)?;
            let fast = yes(p, "Use fast version (parallel builds)? [y/N] ")?.then(update::Jobs::here);
            cmd_install_opts(ctx, &w, &install::InstallOptions { binpkg: bin, autounmask: true, fast, ..Default::default() }, p)
        }
        MenuItem::Remove => {
            let w = words(p, "Packages to remove: ");
            if w.is_empty() { return Ok(0); }
            cmd_remove(ctx, &RemoveArgs { packages: w, deselect_only: false }, p)
        }
        MenuItem::Search => {
            let w = words(p, "Search query: ");
            match w.first() {
                Some(q) => cmd_search(ctx, &SearchArgs { query: q.clone(), limit: 25 }),
                None => Ok(0),
            }
        }
        MenuItem::Inspect => {
            let w = words(p, "Package to inspect: ");
            match w.first() {
                Some(q) => cmd_info(ctx, &InfoArgs { package: q.clone(), deps: false, rdeps: false, uses: false, files: false }, p),
                None => Ok(0),
            }
        }
        MenuItem::History => cmd_history(ctx, &HistoryArgs { limit: 20, native: false }),
        MenuItem::Maintenance => maintenance(ctx, p),
        MenuItem::UseFlags => {
            let Some(pkg) = words(p, "Package: ").first().cloned() else { return Ok(0) };
            crate::maint::cmd_use(ctx, &pkg, &[], false, p)?;
            let changes = words(p, "Changes (+flag -flag; Enter for none): ");
            if changes.is_empty() {
                return Ok(0);
            }
            crate::maint::cmd_use(ctx, &pkg, &changes, false, p)
        }
        MenuItem::Variants => {
            crate::variants::cmd_list(ctx)?;
            let w = words(p, "Package to build two variants of (or: pick <pkg> <name> | bench <pkg> | drop <pkg>; Enter returns): ");
            let after = crate::variants::After::default();
            match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                [] => Ok(0),
                ["pick", pkg, name] => crate::variants::cmd_pick(ctx, pkg, name, p),
                ["bench", pkg] => crate::variants::cmd_bench(ctx, pkg, &after, p),
                ["drop", pkg] => crate::variants::cmd_drop(ctx, pkg, None, p),
                [pkg] => crate::variants::cmd_variant(ctx, pkg, None, &after, p),
                _ => {
                    p.say("Not understood; nothing was run.");
                    Ok(0)
                }
            }
        }
        MenuItem::Overlays => {
            crate::maint::cmd_overlay_list(ctx, false, None)?;
            let w = words(p, "e <name> to enable, d <name> to disable, a [word] to list available, Enter returns: ");
            match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["e", names @ ..] if !names.is_empty() => crate::maint::cmd_overlay_enable(ctx, &names.iter().map(|s| s.to_string()).collect::<Vec<_>>(), p),
                ["d", names @ ..] if !names.is_empty() => crate::maint::cmd_overlay_disable(ctx, &names.iter().map(|s| s.to_string()).collect::<Vec<_>>(), false, p),
                ["a"] => crate::maint::cmd_overlay_list(ctx, true, None),
                ["a", word] => crate::maint::cmd_overlay_list(ctx, true, Some(word)),
                _ => Ok(0),
            }
        }
        MenuItem::RawEmerge => {
            let w = words(p, "emerge arguments: ");
            cmd_raw_emerge(ctx, &w)
        }
        MenuItem::Updates => cmd_updates(ctx),
        MenuItem::Exit => Ok(0),
    }
}

#[cfg(feature = "tui")]
pub(crate) fn run_dashboard(ctx: &Ctx) -> Result<i32> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("port: the interactive interface needs a terminal. See `port --help` for direct commands.");
        return Ok(2);
    }
    crate::timing::mark("dashboard start");
    // Checks run in the background: the screen appears immediately and fills in as results arrive.
    let mut feed = if ctx.cfg.preflight.enabled && !ctx.no_tui {
        let state = ctx.cfg.paths.state_dir_or_default();
        let (rx, expected) = crate::preflight::spawn_all(&ctx.cfg, &ctx.exec, std::time::Duration::from_secs(ctx.cfg.preflight.timeout_secs), state);
        let c = ctx.cfg.clone();
        let (euid, no_tui) = (ctx.euid, ctx.no_tui);
        let sync = sync_line(&ctx.cfg);
        Some(ui::app::Feed {
            rx,
            expected,
            banner: Box::new(move |facts| larry_banner_for(&c, euid, no_tui, facts).into_iter().chain(sync.clone()).collect()),
        })
    } else {
        None
    };
    let banner: Vec<String> = larry_banner(ctx, &[]).into_iter().chain(sync_line(&ctx.cfg)).collect();
    let theme = load_theme(ctx);
    let mut p = StdioPrompter;
    let mut bin = ctx.cfg.binpkg.mode;
    let journals = change_journals(ctx);
    let mut notice: Option<String> = None;
    loop {
        let Some(items) = ui::app::pick_actions(&theme, &mut bin, banner.clone(), ctx.cfg.interface.mouse, feed.take(), ctx.euid != 0 && ctx.cfg.behavior.elevation != crate::config::Elevation::None, notice.take())? else { return Ok(0) };
        let marks = journal_marks(&journals);
        if ctx.euid != 0 && items.iter().any(|i| i.needs_root()) {
            // Needs root: re-run this queue through sudo/doas on this terminal. The tool asks for the
            // password itself; afterwards we are back here.
            elevate_queue(ctx, &items, bin);
        } else {
            run_items(ctx, &items, &mut p, bin);
        }
        notice = config_changes_since(&journals, &marks);
        match p.ask("\nPress Enter to return to the menu (q to quit): ")? {
            Some(a) if a.trim().eq_ignore_ascii_case("q") => return Ok(0),
            None => return Ok(0),
            _ => {}
        }
    }
}

/// Bare `port`: a short numbered menu on a terminal, plain help otherwise (scripts, cron). Never a
/// full-screen interface; that is `portui`.
pub(crate) fn run_text_menu(ctx: &Ctx) -> Result<i32> {
    use std::io::Write;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        crate::entry::command().print_help()?;
        println!();
        return Ok(0);
    }
    for l in larry_banner(ctx, &[]).into_iter().chain(sync_line(&ctx.cfg)) {
        println!("{l}");
    }
    let mut p = StdioPrompter;
    let bin = ctx.cfg.binpkg.mode;
    let mut last = 0;
    // Like the dashboard: back to the menu after each run until Enter or q.
    loop {
        println!("port — choose actions (e.g. 1 or 1,4; Enter or q quits). Full-screen dashboard: portui\n");
        for (i, (m, label)) in ui::menu::ITEMS.iter().enumerate() {
            let tag = if ctx.euid != 0 && m.needs_root() { "  [root]" } else { "" };
            println!("  {:>2}. {label}{tag}", i + 1);
        }
        print!("\n> ");
        std::io::stdout().flush()?;
        let Some(answer) = p.ask("")? else { return Ok(last) };
        let a = answer.trim();
        if a.is_empty() || a.eq_ignore_ascii_case("q") {
            return Ok(last);
        }
        let picked = match ui::menu::parse_queue_groups(a) {
            Ok(x) => x,
            Err(e) => {
                println!("{e}\n");
                continue;
            }
        };
        if picked.contains(&MenuItem::Exit) {
            return Ok(last);
        }
        last = if ctx.euid != 0 && picked.iter().any(|i| i.needs_root()) {
            elevate_queue(ctx, &picked, bin).unwrap_or(crate::exitcode::PRECONDITION)
        } else {
            run_items(ctx, &picked, &mut p, bin);
            0
        };
        println!();
    }
}

/// "Repositories synced 3 h ago" (from emerge.log), or nothing when that is unknown.
pub(crate) fn sync_line(cfg: &Config) -> Option<String> {
    crate::workflow::update::sync_age(cfg).map(|a| format!("Repositories synced {}", crate::backend::emergelog::age_words(a)))
}

/// Larry's banner lines for this launch, or empty when Larry is off or has nothing true to say.
pub(crate) fn larry_banner(ctx: &Ctx, facts: &[crate::preflight::Fact]) -> Vec<String> {
    larry_banner_for(&ctx.cfg, ctx.euid, ctx.no_tui, facts)
}

pub(crate) fn larry_banner_for(cfg: &Config, euid: u32, no_tui: bool, facts: &[crate::preflight::Fact]) -> Vec<String> {
    use crate::ui::larry;
    let on = larry::enabled(cfg.interface.larry, no_tui, crate::jsonout::on(), std::io::stdout().is_terminal(), std::env::var_os("NO_COLOR").is_some());
    if !on {
        return Vec::new();
    }
    let conf_dir = if euid == 0 { std::path::PathBuf::from("/etc/port") } else { Config::default_path().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default() };
    let custom = std::fs::read_to_string(conf_dir.join("larry.toml")).map(|t| larry::parse_flavor(&t)).unwrap_or_default();
    let state = cfg.paths.state_dir_or_default();
    let recent_path = state.join("larry.recent");
    let recent = larry::load_recent(&recent_path);
    let day = crate::runner::logging::now_secs_pub() / 86_400;
    let msg = larry::choose(&larry::fact_lines(facts), &larry::flavor_or_default(custom), &recent, &larry::Mood { after_failure: false, destructive: false }, day);
    match msg {
        Some(m) => {
            larry::save_recent(&recent_path, recent, &m);
            larry::render(&m, larry::greeting_name().as_deref())
        }
        None => Vec::new(),
    }
}

/// `theme = "custom"` reads named color slots from `theme.toml` next to the config (never code);
/// a missing or invalid file falls back to the default theme with a warning.
#[cfg(feature = "tui")]
pub fn load_theme(ctx: &Ctx) -> Theme {
    if ctx.cfg.ui.theme != "custom" {
        return Theme::by_name(&ctx.cfg.ui.theme);
    }
    let dir = if ctx.euid == 0 { std::path::PathBuf::from("/etc/port") } else { Config::default_path().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default() };
    match std::fs::read_to_string(dir.join("theme.toml")).map_err(|e| e.to_string()).and_then(|t| Theme::from_toml(&t)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("warning: custom theme ignored ({e})");
            Theme::by_name("catppuccin-mocha")
        }
    }
}

/// Runs queued dashboard actions in order, honoring `behavior.stop_on_failure`.
pub fn run_items(ctx: &Ctx, items: &[ui::menu::MenuItem], p: &mut dyn Prompter, bin: BinpkgMode) {
    for &it in items {
        println!("\n══ {} ══", it.label());
        match run_menu_item(ctx, it, p, bin) {
            Ok(0) => {}
            Ok(c) => {
                println!("\n{} finished with exit code {c}.", it.label());
                if ctx.cfg.behavior.stop_on_failure {
                    println!("Remaining queued actions skipped (behavior.stop_on_failure).");
                    break;
                }
            }
            Err(e) => {
                eprintln!("port: {e:#}");
                if ctx.cfg.behavior.stop_on_failure {
                    break;
                }
            }
        }
    }
}

/// From the dashboard (not root): run the queue as root via sudo/doas, then come back.
pub fn elevate_queue(ctx: &Ctx, items: &[ui::menu::MenuItem], bin: BinpkgMode) -> Option<i32> {
    elevate_queue_with(ctx, items, bin, &|n| crate::elevate::find_in_system_dirs(n), &crate::elevate::is_root_trusted)
}

pub fn elevate_queue_with(
    ctx: &Ctx,
    items: &[ui::menu::MenuItem],
    bin: BinpkgMode,
    find: &dyn Fn(&str) -> Option<std::path::PathBuf>,
    trusted: &dyn Fn(&std::path::Path) -> bool,
) -> Option<i32> {
    let exe = std::env::current_exe().unwrap_or_default();
    let plan = match crate::elevate::plan(ctx.euid, ctx.cfg.behavior.elevation, &exe, items, bin, find, trusted) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("port: {e}");
            return None;
        }
    };
    println!("\nThese actions need root. Running them through {} (you will be asked for your password by {} itself):", plan.program.display(), plan.program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    match crate::elevate::run(&ctx.exec, &plan) {
        Ok(c) => {
            if c != 0 {
                println!("\nThe elevated run ended with exit code {c} (a wrong password, a refusal by sudo, or a failed action; see above).");
            }
            Some(c)
        }
        Err(e) => {
            eprintln!("port: could not start {}: {e}", plan.program.display());
            None
        }
    }
}
