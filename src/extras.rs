//! Smaller commands: stats, moo, tip, doctor, edit, security, config check.
use crate::commands::Ctx;
use crate::config::Config;
use crate::errors::PortError;
use crate::workflow::check::{Finding, Level};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/* ---------------- stats (from emerge.log) ---------------- */

#[derive(Debug, Default, PartialEq)]
pub struct Stats {
    pub packages: usize,
    pub total_secs: u64,
    pub longest: Option<(String, u64)>,
    pub busiest_month: Option<(String, usize)>,
}

/// `TS:  >>> emerge (1 of 3) cat/pkg-1 to /` paired with `TS:  ::: completed emerge (1 of 3) cat/pkg-1 to /`.
pub fn parse_stats(log: &str) -> Stats {
    let mut open: BTreeMap<String, u64> = BTreeMap::new();
    let mut s = Stats::default();
    let mut months: BTreeMap<String, usize> = BTreeMap::new();
    for l in log.lines() {
        let Some((ts, rest)) = l.split_once(':') else { continue };
        let Ok(ts) = ts.trim().parse::<u64>() else { continue };
        let rest = rest.trim_start();
        let pkg_of = |r: &str| r.split_once(") ").and_then(|(_, p)| p.split_whitespace().next()).map(String::from);
        if let Some(r) = rest.strip_prefix(">>> emerge (") {
            if let Some(p) = pkg_of(r) {
                open.insert(p, ts);
            }
        } else if let Some(r) = rest.strip_prefix("::: completed emerge (") {
            if let Some(p) = pkg_of(r) {
                s.packages += 1;
                if let Some(start) = open.remove(&p) {
                    let d = ts.saturating_sub(start);
                    s.total_secs += d;
                    if s.longest.as_ref().is_none_or(|(_, m)| d > *m) {
                        s.longest = Some((p, d));
                    }
                }
                let (y, m, ..) = crate::runner::logging::civil_from_epoch(ts);
                *months.entry(format!("{y:04}-{m:02}")).or_default() += 1;
            }
        }
    }
    s.busiest_month = months.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)));
    s
}

/// `45s`, `3m 05s`, `2h 07m`.
pub fn hms(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

pub fn cmd_stats(ctx: &Ctx) -> Result<i32> {
    let log = std::fs::read_to_string(&ctx.cfg.paths.emerge_log).map_err(|e| PortError::Precondition(format!("cannot read {}: {e}", ctx.cfg.paths.emerge_log.display())))?;
    let s = parse_stats(&log);
    if crate::jsonout::on() {
        crate::jsonout::emit(&crate::jsonout::stats(&s));
        return Ok(0);
    }
    println!("Packages merged:  {}", s.packages);
    println!("Total compile time: {}", hms(s.total_secs));
    match &s.longest {
        Some((p, d)) => println!("Longest build:    {p} ({})", hms(*d)),
        None => println!("Longest build:    (none recorded)"),
    }
    match &s.busiest_month {
        Some((m, n)) => println!("Busiest month:    {m} ({n} packages)"),
        None => println!("Busiest month:    (none recorded)"),
    }
    println!("(from {}; not stored by port)", ctx.cfg.paths.emerge_log.display());
    Ok(0)
}

/* ---------------- moo / tip ---------------- */

pub const TIPS: [&str; 8] = [
    "`port rebuild pkg --append-cflags=-g` rebuilds one package with extra flags and never touches make.conf.",
    "`port clean --report` lists everything cleanable with sizes and changes nothing.",
    "`port why <atom>` tells you whether a package is in @world or only a dependency.",
    "`port check` is scriptable: exit 0 means clean, 1 means something needs attention.",
    "`1+2` in the menu groups items; incompatible system-changing groups are rejected.",
    "`port verify` compares an installed package's recorded flags with the vdb.",
    "`port tune` gives estimates only after enough recorded runs and never edits files.",
    "`port edit make.conf` opens the file safely with a lock and your editor.",
];

pub fn tip_for(day: u64) -> &'static str {
    TIPS[(day as usize) % TIPS.len()]
}

pub fn cmd_tip() -> Result<i32> {
    println!("{}", tip_for(crate::runner::logging::now_secs_pub() / 86_400));
    Ok(0)
}

/// Original ASCII art; does not call `emerge --moo`.
pub fn cmd_moo() -> Result<i32> {
    for l in crate::ui::larry::render("Moo.", None) {
        println!("{l}");
    }
    Ok(0)
}

/* ---------------- doctor ---------------- */

fn writable_dir_or_parent(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut cur = Some(p);
    while let Some(c) = cur {
        if c.exists() {
            let Ok(cs) = std::ffi::CString::new(c.as_os_str().as_bytes()) else { return false };
            // SAFETY: valid C string; access has no other preconditions.
            return unsafe { libc::access(cs.as_ptr(), libc::W_OK) == 0 };
        }
        cur = c.parent();
    }
    false
}

pub fn doctor(cfg: &Config, ctx_exec: &crate::runner::executor::Executor, euid: u32, config_origin: &str) -> Vec<Finding> {
    let f = |level, name: &str, detail: String| Finding { level, name: name.into(), detail };
    let mut v = Vec::new();
    match ctx_exec.capture("emerge", &["--version".into()]) {
        Ok(r) if r.outcome.success() => match crate::workflow::preview::version_warning(&r.stdout) {
            None => v.push(f(Level::Ok, "Portage", r.stdout.trim().to_string())),
            Some(w) => v.push(f(Level::Warn, "Portage", w)),
        },
        _ => v.push(f(Level::Fail, "Portage", "emerge not found or failed".into())),
    }
    for t in crate::backend::optional::TOOLS {
        let found = ctx_exec.which(t.program).is_some();
        v.push(f(if found { Level::Ok } else { Level::Info }, t.program, if found { "found".into() } else { format!("missing ({}): {}", t.package, t.purpose) }));
    }
    if ctx_exec.which("portageq").is_none() {
        v.push(f(Level::Fail, "portageq", "required tool missing (sys-apps/portage)".into()));
    }

    v.push(f(Level::Ok, "Config", config_origin.to_string()));
    let state = cfg.paths.state_dir_or_default();
    for (label, dir) in [("History directory", state), ("Session log directory", crate::runner::logging::default_session_dir())] {
        let ok = writable_dir_or_parent(&dir);
        v.push(f(if ok { Level::Ok } else { Level::Warn }, label, format!("{} {}", dir.display(), if ok { "is writable" } else { "is not writable by this user (run with sudo for root-owned locations)" })));
    }
    match std::fs::File::open(&cfg.paths.emerge_log) {
        Ok(_) => v.push(f(Level::Ok, "emerge.log", format!("{} readable", cfg.paths.emerge_log.display()))),
        Err(e) => v.push(f(Level::Warn, "emerge.log", format!("{}: {e}", cfg.paths.emerge_log.display()))),
    }
    match crate::backend::eix::index_state(&cfg.paths.eix_cache, &cfg.paths.repos_dir) {
        crate::backend::eix::IndexState::Fresh => v.push(f(Level::Ok, "eix index", "up to date".into())),
        s => v.push(f(Level::Info, "eix index", crate::backend::eix::stale_hint(&s).unwrap_or_default())),
    }
    let sudo = std::env::var("SUDO_USER").ok().filter(|u| !u.is_empty());
    v.push(f(Level::Info, "Privileges", match (euid, sudo) {
        (0, Some(u)) => format!("running as root via sudo (invoked by {u})"),
        (0, None) => "running as root".into(),
        _ => "unprivileged: commands that change the system need `sudo port ...`".into(),
    }));
    v
}

/// Replaces the host name, home directories and user names with placeholders.
pub fn scrub(text: &str, host: &str, users: &[(String, String)]) -> String {
    let mut t = text.to_string();
    for (user, home) in users {
        if home.len() > 1 {
            t = t.replace(home.as_str(), "/home/USER");
        }
        if user.len() > 2 && user != "root" && user != "portage" {
            t = t.replace(user.as_str(), "USER");
        }
    }
    if host.len() > 2 && host != "localhost" {
        t = t.replace(host, "HOSTNAME");
    }
    t
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").or_else(|_| std::fs::read_to_string("/etc/hostname")).unwrap_or_default().trim().to_string()
}

/// (user, home) of the invoking user (`$SUDO_USER`/`$USER`) for scrubbing.
fn invoking_users() -> Vec<(String, String)> {
    let mut v = Vec::new();
    for var in ["SUDO_USER", "USER", "LOGNAME"] {
        if let Ok(u) = std::env::var(var) {
            let home = std::fs::read_to_string("/etc/passwd")
                .unwrap_or_default()
                .lines()
                .find_map(|l| {
                    let f: Vec<&str> = l.split(':').collect();
                    (f.len() > 5 && f[0] == u).then(|| f[5].to_string())
                })
                .unwrap_or_default();
            if !v.iter().any(|(x, _): &(String, String)| *x == u) {
                v.push((u, home));
            }
        }
    }
    v
}

fn newest_build_log(tmpdir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    for cat in std::fs::read_dir(tmpdir).ok()?.flatten() {
        for pkg in std::fs::read_dir(cat.path()).into_iter().flatten().flatten() {
            let p = pkg.path().join("temp/build.log");
            if let Ok(m) = std::fs::metadata(&p).and_then(|m| m.modified()) {
                if best.as_ref().is_none_or(|(t, _)| m > *t) {
                    best = Some((m, p));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Paste-ready bug report: emerge --info, tool versions and the tail of a build log, scrubbed of
/// the host name and the invoking user's name and home directory. Read-only.
pub fn cmd_doctor_report(ctx: &Ctx, log: Option<&std::path::Path>) -> Result<i32> {
    let run = |prog: &str, args: &[&str]| -> String {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match ctx.exec.capture_timeout(prog, &a, std::time::Duration::from_secs(60)) {
            Ok(c) => format!("{}{}", c.stdout, c.stderr).trim_end().to_string(),
            Err(e) => format!("({prog} unavailable: {e})"),
        }
    };
    let first = |s: String| s.lines().next().unwrap_or("").to_string();
    let mut out = String::new();
    out.push_str("### port bug report\n\n");
    out.push_str(&format!("- port: {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!("- kernel: {}\n", crate::workflow::clean_report::running_kernel()));
    for (tool, args) in [("emerge", &["--version"][..]), ("eix", &["--version"][..]), ("gcc", &["--version"][..]), ("clang", &["--version"][..]), ("rustc", &["--version"][..]), ("ld", &["--version"][..])] {
        if ctx.exec.which(tool).is_some() {
            out.push_str(&format!("- {tool}: {}\n", first(run(tool, args))));
        }
    }
    out.push_str("\n<details><summary>emerge --info</summary>\n\n```\n");
    out.push_str(&run("emerge", &["--info"]));
    out.push_str("\n```\n</details>\n");
    let log = log.map(|p| p.to_path_buf()).or_else(|| newest_build_log(&ctx.cfg.paths.portage_tmpdir));
    if let Some(p) = log {
        match std::fs::read_to_string(&p) {
            Ok(t) => {
                let v: Vec<&str> = t.lines().collect();
                let tail = v[v.len().saturating_sub(100)..].iter().map(|l| crate::runner::term::strip_ansi(l)).collect::<Vec<_>>().join("\n");
                out.push_str(&format!("\n<details><summary>last 100 lines of {}</summary>\n\n```\n{tail}\n```\n</details>\n", p.display()));
            }
            Err(e) => out.push_str(&format!("\n(build log {} unreadable: {e})\n", p.display())),
        }
    }
    let text = scrub(&out, &hostname(), &invoking_users());
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({ "report": text }));
    } else {
        println!("{text}");
        eprintln!("Host name, user name and home directory were replaced; check the text before posting it.");
    }
    Ok(0)
}

pub fn cmd_doctor(ctx: &Ctx) -> Result<i32> {
    let f = doctor(&ctx.cfg, &ctx.exec, ctx.euid, "loaded and valid");
    let code = if f.iter().any(|x| x.level == Level::Fail) { 1 } else { 0 };
    if crate::jsonout::on() {
        crate::jsonout::emit(&crate::jsonout::findings(&f, code));
    } else {
        println!("{}", crate::workflow::check::render(&f));
    }
    Ok(code)
}

/* ---------------- edit ---------------- */

/// Resolves `name` strictly inside `<etc>/portage/`: no `..` escapes, and the final canonical path
/// (symlinks resolved) must stay inside the canonical portage directory.
pub fn resolve_edit_target(etc_dir: &Path, name: &str) -> Result<PathBuf, PortError> {
    let base = etc_dir.join("portage");
    let base_c = std::fs::canonicalize(&base).map_err(|e| PortError::Precondition(format!("{}: {e}", base.display())))?;
    let rel = Path::new(name);
    let joined = if rel.is_absolute() { rel.to_path_buf() } else { base.join(rel) };
    let file_name = joined.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if file_name.starts_with("._cfg") || file_name.starts_with(".cfg") {
        return Err(PortError::Precondition("pending config updates are merged with dispatch-conf (or etc-update), not edited by hand: run `sudo dispatch-conf`".into()));
    }
    let canon = match std::fs::canonicalize(&joined) {
        Ok(c) => c,
        Err(_) => {
            // a new file: its parent must exist and resolve inside the directory
            let parent = joined.parent().ok_or_else(|| PortError::Precondition("invalid path".into()))?;
            std::fs::canonicalize(parent).map_err(|e| PortError::Precondition(format!("{}: {e}", parent.display())))?.join(&file_name)
        }
    };
    if !canon.starts_with(&base_c) {
        return Err(PortError::Precondition(format!("{} resolves outside {} (symlinks and `..` are not followed out of it)", name, base.display())));
    }
    Ok(canon)
}

/// `$SUDO_EDITOR`, `$EDITOR`, `$VISUAL`, then `nano`, then `vi`.
pub fn editor_candidates(get: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut v: Vec<String> = ["SUDO_EDITOR", "EDITOR", "VISUAL"].iter().filter_map(|k| get(k)).filter(|s| !s.trim().is_empty()).collect();
    v.push("nano".into());
    v.push("vi".into());
    v
}

/// Holds the flock for as long as it lives (released when the file closes on drop).
struct EditLock(#[allow(dead_code)] std::fs::File);

fn lock_edit(dir: &Path) -> Result<EditLock, PortError> {
    use std::os::unix::io::AsRawFd;
    std::fs::create_dir_all(dir).map_err(|e| PortError::Precondition(format!("{}: {e}", dir.display())))?;
    let f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("edit.lock")).map_err(|e| PortError::Precondition(e.to_string()))?;
    // SAFETY: valid fd owned by `f`.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(PortError::Precondition("another `port edit` is already running (lock held)".into()));
    }
    Ok(EditLock(f))
}

pub fn cmd_edit(ctx: &Ctx, name: &str) -> Result<i32> {
    let user = if ctx.euid == 0 { crate::notify::invoking_uid(std::env::var("SUDO_UID").ok().as_deref()) } else { None };
    cmd_edit_with(ctx, name, user, &mut crate::resolver::selection::StdioPrompter)
}

/// `user`: who ran `sudo` (None for a real root login). Works like `sudoedit`: your editor runs as
/// you on a private copy, never as root; port then shows the diff and, after a yes, writes it back.
pub fn cmd_edit_with(ctx: &Ctx, name: &str, user: Option<u32>, p: &mut dyn crate::resolver::selection::Prompter) -> Result<i32> {
    crate::runner::permissions::require_root(ctx.euid, "edit", &format!("edit {name}"))?;
    if ctx.cfg.security.refuses_under_sudo(ctx.euid, user.is_some()) {
        return Err(PortError::Precondition(format!("`port edit` is turned off under sudo ([security] sudo = \"restricted\" in {})", crate::config::SYSTEM_CONFIG)).into());
    }
    let target = resolve_edit_target(&ctx.cfg.paths.etc_dir, name)?;
    if crate::commands::dry_run() {
        println!("Dry run: would edit {}", target.display());
        return Ok(0);
    }
    let _lock = lock_edit(&ctx.cfg.paths.run_dir)?;
    let (prog, mut args) = find_editor(ctx)?;
    let Some(uid) = user else {
        args.push(target.display().to_string());
        return Ok(ctx.exec.run_inherit(&prog, &args)?.code());
    };
    let before = match std::fs::read(&target) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(PortError::Precondition(format!("{}: {e}", target.display())).into()),
    };
    let gid = crate::runner::permissions::primary_gid(uid).unwrap_or(uid);
    let file_name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let (dir, copy) = private_copy(uid, gid, &file_name, &before).map_err(|e| PortError::Precondition(format!("making a private copy: {e}")))?;
    args.push(copy.display().to_string());
    let code = run_as(ctx, &prog, &args, uid, gid)?;
    if code != 0 {
        println!("The editor exited with {code}; {} was not changed. Your copy: {}", target.display(), copy.display());
        return Ok(code);
    }
    let after = crate::patches::read_bytes_as(ctx, Some(uid), &copy)?;
    if after == before {
        let _ = std::fs::remove_dir_all(&dir);
        println!("No changes; {} left as it was.", target.display());
        return Ok(0);
    }
    show_diff(ctx, &target, &after);
    if !crate::resolver::selection::confirm(p, &format!("Write these changes to {}? [y/N] ", target.display()))? {
        println!("Not written. Your edited copy is kept at {}", copy.display());
        return Ok(crate::exitcode::CANCELLED);
    }
    write_back(&target, &after).map_err(|e| PortError::Precondition(format!("writing {}: {e}", target.display())))?;
    let _ = std::fs::remove_dir_all(&dir);
    crate::maint::record(ctx, "edit", &target.display().to_string(), 0);
    println!("Saved {}.", target.display());
    Ok(0)
}

/// The first editor from `editor_candidates` that exists in the system directories.
fn find_editor(ctx: &Ctx) -> Result<(String, Vec<String>), PortError> {
    for cand in editor_candidates(&|k| std::env::var(k).ok()) {
        let Ok(parts) = shell_words::split(&cand) else { continue };
        let Some((prog, args)) = parts.split_first() else { continue };
        if ctx.exec.which(prog).is_some() {
            return Ok((prog.clone(), args.to_vec()));
        }
    }
    Err(PortError::Precondition("no usable editor found (tried $SUDO_EDITOR, $EDITOR, $VISUAL, nano, vi)".into()))
}

/// A fresh 0700 directory in /tmp holding a 0600 copy of `content`, both owned by `uid`.
fn private_copy(uid: u32, gid: u32, name: &str, content: &[u8]) -> std::io::Result<(PathBuf, PathBuf)> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let mut n = 0u32;
    let dir = loop {
        let d = Path::new("/tmp").join(format!("port-edit-{}-{}", std::process::id(), nanos.wrapping_add(n)));
        match std::fs::DirBuilder::new().mode(0o700).create(&d) {
            Ok(()) => break d,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    };
    let file = dir.join(name);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file)?;
    f.write_all(content)?;
    std::os::unix::fs::chown(&file, Some(uid), Some(gid))?;
    std::os::unix::fs::chown(&dir, Some(uid), Some(gid))?;
    Ok((dir, file))
}

/// Runs the editor as `uid` with the terminal inherited (port ignores SIGINT meanwhile).
fn run_as(ctx: &Ctx, prog: &str, args: &[String], uid: u32, gid: u32) -> Result<i32, PortError> {
    use std::os::unix::process::CommandExt;
    let mut cmd = ctx.exec.command_for(prog, args).map_err(|e| PortError::Precondition(e.to_string()))?;
    cmd.uid(uid).gid(gid);
    // SAFETY: getpwuid returns static storage or null; read immediately.
    let pw = unsafe { libc::getpwuid(uid) };
    if !pw.is_null() {
        // SAFETY: pw is non-null and pw_dir is a C string.
        let home = unsafe { std::ffi::CStr::from_ptr((*pw).pw_dir) };
        cmd.env("HOME", <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(home.to_bytes()));
    }
    // SAFETY: signal() with SIG_IGN/restore is process-local.
    let prev = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    let res = cmd.status();
    unsafe {
        libc::signal(libc::SIGINT, prev);
    }
    let st = res.map_err(|e| PortError::Precondition(format!("{prog}: {e}")))?;
    Ok(crate::runner::executor::RunOutcome::from_status(st).code())
}

/// `diff -u` of the file against the edited text (fed on stdin, so root never opens your copy).
fn show_diff(ctx: &Ctx, target: &Path, after: &[u8]) {
    use std::io::Write;
    let old = if target.exists() { target.display().to_string() } else { "/dev/null".into() };
    let t = target.display().to_string();
    let args: Vec<String> = vec!["-u".into(), "--label".into(), t.clone(), "--label".into(), format!("{t} (edited)"), old, "-".into()];
    let Ok(mut cmd) = ctx.exec.command_for("diff", &args) else {
        println!("(diff is not installed; the change is not shown)");
        return;
    };
    let Ok(mut child) = cmd.stdin(std::process::Stdio::piped()).spawn() else { return };
    if let Some(mut i) = child.stdin.take() {
        let _ = i.write_all(after);
    }
    let _ = child.wait();
}

/// Replaces `target` atomically (temp file in the same directory, then rename), keeping its mode.
fn write_back(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mode = std::fs::metadata(target).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o644);
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = target.with_file_name(format!(".{name}.port-edit"));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).mode(0o600).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, target)
}

/* ---------------- pending config updates ---------------- */

/// The file a `._cfgNNNN_name` update would replace: `name` in the same directory.
pub fn cfg_original(update: &Path) -> Option<PathBuf> {
    let name = update.file_name()?.to_string_lossy().into_owned();
    let rest = name.strip_prefix("._cfg")?;
    let (num, orig) = rest.split_once('_')?;
    (num.len() == 4 && num.bytes().all(|b| b.is_ascii_digit()) && !orig.is_empty()).then(|| update.with_file_name(orig))
}

/// `port etc`: every pending `._cfg*` update with a short diff, then (as root, after a yes)
/// dispatch-conf, which does the merging. port itself never merges or deletes them.
pub fn cmd_etc(ctx: &Ctx, p: &mut dyn crate::resolver::selection::Prompter) -> Result<i32> {
    const SHOW: usize = 40;
    let files = crate::workflow::check::pending_config_updates(&ctx.cfg.paths.etc_dir, 6);
    if crate::jsonout::on() {
        crate::jsonout::emit(&serde_json::json!({"pending": files.iter().map(|f| {
            let orig = cfg_original(f);
            serde_json::json!({"update": f, "replaces": orig, "new_file": orig.as_ref().is_some_and(|o| !o.exists())})
        }).collect::<Vec<_>>()}));
        return Ok(0);
    }
    if files.is_empty() {
        println!("No pending config updates.");
        return Ok(0);
    }
    println!("{} pending config update(s):", files.len());
    for f in &files {
        let Some(orig) = cfg_original(f) else { continue };
        println!("\n== {}", orig.display());
        if !orig.exists() {
            println!("   (a new file: {})", f.display());
            continue;
        }
        let args: Vec<String> = vec!["-u".into(), orig.display().to_string(), f.display().to_string()];
        match ctx.exec.capture("diff", &args) {
            Ok(r) if r.outcome.code() <= 1 => {
                let lines: Vec<&str> = r.stdout.lines().collect();
                for l in lines.iter().take(SHOW) {
                    println!("   {l}");
                }
                if lines.len() > SHOW {
                    println!("   ... {} more line(s); dispatch-conf shows all", lines.len() - SHOW);
                }
                if lines.is_empty() {
                    println!("   (identical content)");
                }
            }
            Ok(r) => println!("   (cannot compare: {})", r.stderr.trim()),
            Err(_) => println!("   (diff is not installed)"),
        }
    }
    if ctx.euid != 0 {
        println!("\nMerge them with: sudo port etc   (runs dispatch-conf, which asks per file)");
        return Ok(0);
    }
    if crate::commands::dry_run() {
        println!("\nDry run: would run dispatch-conf");
        return Ok(0);
    }
    crate::backend::optional::require_tool(&ctx.exec, "dispatch-conf", "It comes with sys-apps/portage.")?;
    if !crate::resolver::selection::confirm(p, "\nRun dispatch-conf now to merge them (it asks per file)? [y/N] ")? {
        println!("Nothing merged.");
        return Ok(crate::exitcode::CANCELLED);
    }
    Ok(ctx.exec.run_inherit("dispatch-conf", &[])?.code())
}

/* ---------------- security ---------------- */

/// True for a `glsa-check --list` line: it starts with an advisory id like `202401-01`.
fn is_advisory_line(l: &str) -> bool {
    let t = l.trim_start().as_bytes();
    t.len() > 9 && t[..6].iter().all(u8::is_ascii_digit) && t[6] == b'-'
}

/// The ` ( pkg pkg ... )` part of a `glsa-check --list` line.
fn glsa_package_part(l: &str) -> Option<&str> {
    let start = l.rfind(" ( ")? + 3;
    let end = l.rfind(')').filter(|&e| e >= start)?;
    Some(&l[start..end])
}

/// Package names in the parentheses of `glsa-check --list` lines (`... ( dev-libs/foo net-misc/bar )`).
pub fn glsa_packages(list: &str) -> Vec<String> {
    let mut out: Vec<String> = list
        .lines()
        .filter(|l| is_advisory_line(l))
        .filter_map(glsa_package_part)
        .flat_map(|inside| inside.split_whitespace().map(String::from).collect::<Vec<_>>())
        .filter(|a| crate::resolver::validate_query(a).is_ok() && a.contains('/'))
        .collect();
    out.sort();
    out.dedup();
    out
}

pub fn cmd_security(ctx: &Ctx, update: bool) -> Result<i32> {
    crate::backend::optional::require_tool(&ctx.exec, "glsa-check", "Install app-portage/gentoolkit.")?;
    let r = ctx.exec.capture("glsa-check", &["--list".into(), "affected".into()])?;
    if !r.outcome.success() {
        return Err(PortError::Precondition(format!("glsa-check failed (exit {})", r.outcome.code())).into());
    }
    let n = r.stdout.lines().filter(|l| is_advisory_line(l)).count();
    print!("{}", r.stdout);
    if n == 0 {
        println!("No advisories affect this system.");
        return Ok(0);
    }
    if !update {
        println!("\n{n} advisory(ies) affect this system. Details: `glsa-check --dump <id>`. Update the affected packages: sudo port security --update");
        return Ok(1);
    }
    // only what is installed: an advisory can name packages this system does not have
    let installed: std::collections::BTreeSet<String> = crate::backend::vdb::scan_names(&ctx.cfg.paths.vdb).iter().map(|p| p.atom()).collect();
    let pkgs: Vec<String> = glsa_packages(&r.stdout).into_iter().filter(|p| installed.contains(p)).collect();
    // glsa-check shortens long package lists to three names and "..."
    let shortened: Vec<&str> = r.stdout.lines().filter(|l| is_advisory_line(l) && glsa_package_part(l).is_some_and(|p| p.contains("..."))).filter_map(|l| l.split_whitespace().next()).collect();
    if !shortened.is_empty() {
        println!("\nNote: glsa-check shortened the package list of {}; check the rest with `glsa-check --dump <id>`.", shortened.join(", "));
    }
    if pkgs.is_empty() {
        println!("\nNone of the named packages is installed under that name; see `glsa-check --dump <id>`.");
        return Ok(1);
    }
    if !crate::commands::dry_run() {
        crate::runner::permissions::require_root(ctx.euid, "security --update", "security --update")?;
    }
    let mut args: Vec<String> = ["--ask", "--verbose", "--update", "--oneshot"].iter().map(|s| s.to_string()).collect();
    if ctx.cfg.output.quiet_build {
        args.push("--quiet-build=y".into());
    }
    args.extend(pkgs.iter().cloned());
    let wf = crate::workflow::Workflow {
        name: "Security updates".into(),
        invocation: "security --update".into(),
        steps: vec![crate::workflow::CommandStep::new("Update affected packages", "emerge", args)
            .root()
            .mode(crate::workflow::RunMode::Progress)
            .note("--oneshot: @world is not changed; Portage picks the newest version it may install.")],
        stop_on_failure: true,
    };
    let code = crate::commands::run_workflow(ctx, &wf)?;
    crate::maint::record(ctx, "security --update", &pkgs.join(" "), code);
    if code == 0 && !crate::commands::dry_run() {
        println!("Check again: port security (an advisory stays listed when its fix is not in the tree yet).");
    }
    Ok(code)
}

/* ---------------- config check ---------------- */

pub fn cmd_config_check(file: Option<&Path>) -> Result<i32> {
    let p = file.map(Path::to_path_buf).or_else(Config::default_path).ok_or_else(|| PortError::Config("no config file path".into()))?;
    let text = std::fs::read_to_string(&p).map_err(|e| PortError::Config(format!("{}: {e}", p.display())))?;
    let cfg = Config::parse(&text).map_err(|e| PortError::Config(format!("{}: {e}", p.display())))?;
    match cfg.validate_untrusted() {
        Ok(()) => println!("{}: valid (also acceptable as a user config under sudo)", p.display()),
        Err(e) => println!("{}: valid, but NOT acceptable as a user config under sudo: {e}", p.display()),
    }
    let table: toml::Table = toml::from_str(&text).unwrap_or_default();
    for section in ["paths", "security"].into_iter().filter(|s| table.contains_key(*s)) {
        println!("note: [{section}] applies to your own runs only; under sudo it is ignored (set it in {})", crate::config::SYSTEM_CONFIG);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_parse() {
        let log = "1700000000:  >>> emerge (1 of 2) a/b-1 to /\n1700000100:  ::: completed emerge (1 of 2) a/b-1 to /\n1700000200:  >>> emerge (2 of 2) c/d-2 to /\n1700000900:  ::: completed emerge (2 of 2) c/d-2 to /\n";
        let s = parse_stats(log);
        assert_eq!((s.packages, s.total_secs), (2, 800));
        assert_eq!(s.longest, Some(("c/d-2".into(), 700)));
        assert_eq!(s.busiest_month, Some(("2023-11".into(), 2)));
        assert_eq!(parse_stats("garbage\n"), Stats::default());
    }

    #[test]
    fn editor_order() {
        let env = |k: &str| match k { "EDITOR" => Some("vim -n".to_string()), "VISUAL" => Some("emacs".into()), _ => None };
        assert_eq!(editor_candidates(&env), vec!["vim -n", "emacs", "nano", "vi"]);
        let env2 = |k: &str| (k == "SUDO_EDITOR").then(|| "micro".to_string());
        assert_eq!(editor_candidates(&env2)[0], "micro");
    }

    #[test]
    fn tips_rotate_and_are_static() {
        assert_ne!(tip_for(0), tip_for(1));
        assert_eq!(tip_for(0), tip_for(TIPS.len() as u64));
    }
}

/* ---------------- ETA and milestones (from emerge.log) ---------------- */

/// Past build durations per package *name* (version stripped), in seconds.
pub fn durations_by_name(log: &str) -> BTreeMap<String, Vec<u64>> {
    let mut open: BTreeMap<String, u64> = BTreeMap::new();
    let mut out: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for l in log.lines() {
        let Some((ts, rest)) = l.split_once(':') else { continue };
        let Ok(ts) = ts.trim().parse::<u64>() else { continue };
        let rest = rest.trim_start();
        let pkg_of = |r: &str| r.split_once(") ").and_then(|(_, p)| p.split_whitespace().next()).map(String::from);
        if let Some(p) = rest.strip_prefix(">>> emerge (").and_then(pkg_of) {
            open.insert(p, ts);
        } else if let Some(p) = rest.strip_prefix("::: completed emerge (").and_then(pkg_of) {
            if let Some(start) = open.remove(&p) {
                let name = p.split_once('/').and_then(|(c, pf)| crate::backend::vdb::split_pf(pf).map(|(n, _)| format!("{c}/{n}"))).unwrap_or(p);
                out.entry(name).or_default().push(ts.saturating_sub(start));
            }
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct Eta {
    /// Sum of medians for packages with history.
    pub secs: u64,
    pub known: usize,
    /// Packages with no recorded build: not included in `secs`.
    pub unknown: Vec<String>,
    pub samples: usize,
}

fn median(v: &[u64]) -> u64 {
    let mut s = v.to_vec();
    s.sort_unstable();
    s[s.len() / 2]
}

/// Estimate only from this machine's own history; unknown packages are listed, never guessed.
pub fn eta(history: &BTreeMap<String, Vec<u64>>, names: &[String]) -> Eta {
    let mut e = Eta { secs: 0, known: 0, unknown: Vec::new(), samples: 0 };
    for n in names {
        match history.get(n).filter(|v| !v.is_empty()) {
            Some(v) => {
                e.secs += median(v);
                e.known += 1;
                e.samples += v.len();
            }
            None => e.unknown.push(n.clone()),
        }
    }
    e
}

pub fn render_eta(e: &Eta) -> String {
    if e.known == 0 {
        return "Estimated time: unknown (no earlier builds of these packages in emerge.log)".into();
    }
    let mut s = format!("Estimated time: about {} (median of {} earlier build(s) in emerge.log; an estimate, not a promise)", hms(e.secs), e.samples);
    if !e.unknown.is_empty() {
        s.push_str(&format!("; not counted (no history): {}", e.unknown.join(", ")));
    }
    s
}

/// Number of `completed emerge` lines with `start <= ts <= end`.
pub fn completed_between(log: &str, start: u64, end: u64) -> u64 {
    log.lines()
        .filter_map(|l| l.split_once(':'))
        .filter(|(ts, rest)| ts.trim().parse::<u64>().is_ok_and(|t| t >= start && t <= end) && rest.trim_start().starts_with("::: completed emerge ("))
        .count() as u64
}

/// The largest multiple of 100 reached by going from `before` to `after`.
pub fn crossed_milestone(before: u64, after: u64) -> Option<u64> {
    let m = after / 100 * 100;
    (m > 0 && m > before).then_some(m)
}

pub fn counter_path(state: &Path) -> PathBuf {
    state.join("merged.count")
}

pub fn read_counter(p: &Path) -> u64 {
    std::fs::read_to_string(p).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0)
}

/// Adds `n` merged packages to the counter and returns the milestone crossed, if any. The count is
/// real (completed merges seen in emerge.log during runs started by `port`), never invented.
pub fn record_merges(counter: &Path, n: u64) -> Option<u64> {
    if n == 0 {
        return None;
    }
    let before = read_counter(counter);
    let after = before + n;
    if let Some(d) = counter.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(counter, after.to_string());
    crossed_milestone(before, after)
}

#[cfg(test)]
mod more_tests {
    use super::*;

    #[test]
    fn eta_uses_medians_and_lists_unknowns() {
        let log = "100:  >>> emerge (1 of 1) a/b-1 to /
160:  ::: completed emerge (1 of 1) a/b-1 to /
200:  >>> emerge (1 of 1) a/b-2 to /
500:  ::: completed emerge (1 of 1) a/b-2 to /
600:  >>> emerge (1 of 1) a/b-3 to /
700:  ::: completed emerge (1 of 1) a/b-3 to /
";
        let h = durations_by_name(log);
        assert_eq!(h["a/b"], vec![60, 300, 100]);
        let e = eta(&h, &["a/b".into(), "c/d".into()]);
        assert_eq!((e.secs, e.known, e.samples), (100, 1, 3));
        assert_eq!(e.unknown, vec!["c/d".to_string()]);
        assert!(render_eta(&e).contains("not counted") && render_eta(&e).contains("estimate"));
        assert!(render_eta(&eta(&h, &["x/y".into()])).contains("unknown"));
    }

    #[test]
    fn milestones_are_real_counts() {
        assert_eq!(crossed_milestone(95, 101), Some(100));
        assert_eq!(crossed_milestone(100, 150), None);
        assert_eq!(crossed_milestone(0, 99), None);
        assert_eq!(crossed_milestone(99, 305), Some(300));
        let d = tempfile::tempdir().unwrap();
        let p = counter_path(d.path());
        assert_eq!(record_merges(&p, 60), None);
        assert_eq!(record_merges(&p, 45), Some(100));
        assert_eq!(read_counter(&p), 105);
        assert_eq!(record_merges(&p, 0), None);
        assert_eq!(completed_between("5: ::: completed emerge (1 of 1) a/b-1 to /
9: ::: completed emerge (1 of 1) c/d-1 to /
", 6, 20), 1);
    }
}

/* ---------------- config schema ---------------- */

/// JSON Schema (draft 2020-12) derived from `contrib/config.example.toml`, so schema, example and
/// defaults cannot drift apart (a test ties example == Config::default()).
pub fn config_schema() -> serde_json::Value {
    use serde_json::{json, Value};
    let example: toml::Table = toml::from_str(include_str!("../contrib/config.example.toml")).expect("example config parses");
    let ty = |v: &toml::Value| match v {
        toml::Value::Boolean(_) => json!({"type": "boolean", "default": v}),
        toml::Value::Integer(_) => json!({"type": "integer", "minimum": 0, "default": v}),
        toml::Value::String(_) => json!({"type": "string", "default": v}),
        _ => json!({}),
    };
    let mut sections = serde_json::Map::new();
    for (name, sec) in &example {
        let toml::Value::Table(t) = sec else { continue };
        let mut props = serde_json::Map::new();
        for (k, v) in t {
            let mut p = ty(v);
            match (name.as_str(), k.as_str()) {
                ("ui", "theme") => p["enum"] = json!(crate::config::THEMES),
                ("behavior", "elevation") => p["enum"] = json!(["sudo", "doas", "none"]),
                ("autounmask", "keywords") => p["enum"] = json!(["version", "package"]),
                ("binpkg", "mode") => p["enum"] = json!(["inherit", "local", "remote", "local-only", "remote-only"]),
                ("resolver", "fuzzy_distance") => p["maximum"] = json!(5),
                ("paths", _) => p["description"] = json!("From a user-writable config under sudo: absolute path under /etc, /var or /run, no '..'"),
                _ => {}
            }
            props.insert(k.clone(), p);
        }
        if name == "update" {
            props.insert("backtrack".into(), json!({"type": "integer", "minimum": 1, "description": "--backtrack=N (Portage default 10)"}));
        }
        if name == "paths" {
            props.insert("state_dir".into(), json!({"type": "string", "description": "default: /var/lib/port as root, $XDG_STATE_HOME/port otherwise"}));
            props.insert("index".into(), json!({"type": "string", "default": "/var/cache/port/index.bin", "description": "port's package index (built by `sudo port index` and after each sync); \"\" turns it off (lookups use eix)"}));
        }
        sections.insert(name.clone(), json!({"type": "object", "properties": Value::Object(props), "additionalProperties": false}));
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "port configuration",
        "type": "object",
        "properties": Value::Object(sections),
        "additionalProperties": false
    })
}

#[cfg(test)]
mod schema_tests {
    use super::*;

    #[test]
    fn schema_covers_every_example_key_and_forbids_unknown_ones() {
        let s = config_schema();
        assert_eq!(s["additionalProperties"], false);
        let example: toml::Table = toml::from_str(include_str!("../contrib/config.example.toml")).unwrap();
        for (sec, v) in &example {
            let props = &s["properties"][sec.as_str()]["properties"];
            assert!(props.is_object(), "{sec}");
            for k in v.as_table().unwrap().keys() {
                assert!(props.get(k).is_some(), "{sec}.{k}");
            }
            assert_eq!(s["properties"][sec.as_str()]["additionalProperties"], false);
        }
        assert!(s["properties"]["ui"]["properties"]["theme"]["enum"].as_array().unwrap().iter().any(|t| t == "gentoo"));
        assert_eq!(s["properties"]["update"]["properties"]["backtrack"]["type"], "integer");
    }

    #[test]
    fn report_is_scrubbed() {
        let t = super::scrub("box1 /home/alice/x alice root portage", "box1", &[("alice".into(), "/home/alice".into())]);
        assert_eq!(t, "HOSTNAME /home/USER/x USER root portage");
    }
}
