//! Failed-build recovery, Tier 2 (Phase 5): user patches. port never writes or applies a patch on
//! its own and never touches sources. `port patch add <pkg> <file>` takes a fix you have (from the
//! bug tracker or upstream), shows it, and only after confirmation places it in
//! /etc/portage/patches/<cat>/<pn>/, where Portage applies it at the next build (eapply_user,
//! EAPI 6+). Every placed patch is journaled and removable with `port patch remove`.
use crate::backend::vdb;
use crate::commands::{change_journal, dry_run, now_secs, portage_dir, resolve, run_with_autounmask, yes, Ctx};
use crate::errors::PortError;
use crate::resolver::selection::Prompter;
use crate::runner::permissions::require_root;
use crate::workflow::config_journal::{self, Mode};
use crate::workflow::{autounmask, CommandStep, RunMode, Workflow};
use anyhow::Result;
use std::path::{Path, PathBuf};

pub const HEADER: &str = "# added by port";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// A unified diff: at least one `--- ` / `+++ ` pair followed by a `@@ ` hunk.
pub fn is_unified_diff(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    lines.windows(3).any(|w| w[0].starts_with("--- ") && w[1].starts_with("+++ ") && w[2].starts_with("@@ "))
}

/// Files a diff changes (from `+++ b/path`), in order.
pub fn files_touched(text: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for l in text.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            let p = p.split('\t').next().unwrap_or(p).trim();
            let p = p.strip_prefix("b/").unwrap_or(p).to_string();
            if p != "/dev/null" && !v.contains(&p) {
                v.push(p);
            }
        }
    }
    v
}

/// `(added, removed)` line counts.
pub fn diffstat(text: &str) -> (usize, usize) {
    let add = text.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
    let del = text.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
    (add, del)
}

/// The patch directory, only when it stays inside /etc/portage/patches (checked component by
/// component: no `..`, no absolute parts, exactly category/name below it).
pub fn contained_patch_dir(portage_dir: &Path, cp: &str, version: Option<&str>) -> Result<PathBuf, PortError> {
    use std::path::Component;
    let base = portage_dir.join("patches");
    let d = patch_dir(portage_dir, cp, version);
    let rel = d.strip_prefix(&base).map_err(|_| PortError::Precondition(format!("'{cp}' leads outside {}", base.display())))?;
    let parts: Vec<Component> = rel.components().collect();
    if parts.len() != 2 || !parts.iter().all(|c| matches!(c, Component::Normal(_))) {
        return Err(PortError::Precondition(format!("'{cp}' does not name category/package below {}", base.display())));
    }
    Ok(d)
}

/// /etc/portage/patches/<cat>/<pn>[-<version>]
pub fn patch_dir(portage_dir: &Path, cp: &str, version: Option<&str>) -> PathBuf {
    let base = portage_dir.join("patches").join(cp);
    match version {
        Some(v) => {
            let name = base.file_name().map(|n| format!("{}-{v}", n.to_string_lossy())).unwrap_or_default();
            base.with_file_name(name)
        }
        None => base,
    }
}

/// `NN-name.patch` that does not exist yet in `dir` (Portage applies them in name order).
pub fn next_name(dir: &Path, source: &Path) -> String {
    let stem = source.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "fix".into());
    let stem: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    let used: usize = std::fs::read_dir(dir).into_iter().flatten().flatten().count();
    (used + 1..).map(|n| format!("{n:02}-{stem}.patch")).find(|n| !dir.join(n).exists()).unwrap_or_else(|| format!("99-{stem}.patch"))
}

/// Reads the patch with the rights of the person who ran `sudo port`, so root's rights never expose
/// a file that person could not read. The kernel decides: `cat` runs as that user (primary group,
/// no supplementary groups); without sudo the file is read directly.
pub fn read_as_invoking_user(ctx: &Ctx, file: &Path) -> Result<String, PortError> {
    let user = if ctx.euid == 0 { crate::notify::invoking_uid(std::env::var("SUDO_UID").ok().as_deref()) } else { None };
    let bytes = read_bytes_as(ctx, user, file)?;
    String::from_utf8(bytes).map_err(|_| PortError::Precondition(format!("{} is not text; a patch must be text", file.display())))
}

/// Reads `file` (at most 2 MiB) as `user` (`cat` runs as that uid), or directly when `user` is None.
pub fn read_bytes_as(ctx: &Ctx, user: Option<u32>, file: &Path) -> Result<Vec<u8>, PortError> {
    let too_big = || PortError::Precondition(format!("{} is larger than 2 MiB", file.display()));
    let bytes = match user {
        None => {
            let meta = std::fs::metadata(file).map_err(|e| PortError::Precondition(format!("{}: {e}", file.display())))?;
            if meta.len() > MAX_BYTES {
                return Err(too_big());
            }
            std::fs::read(file).map_err(|e| PortError::Precondition(format!("{}: {e}", file.display())))?
        }
        Some(uid) => {
            use std::os::unix::process::CommandExt;
            let gid = crate::runner::permissions::primary_gid(uid).unwrap_or(uid);
            let cat = ctx.exec.which("cat").ok_or_else(|| PortError::Precondition("cat not found in the system directories".into()))?;
            let out = std::process::Command::new(cat)
                .arg("--")
                .arg(file)
                .uid(uid)
                .gid(gid)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| PortError::Precondition(format!("reading {}: {e}", file.display())))?;
            if !out.status.success() {
                return Err(PortError::Precondition(format!("{}: you cannot read this file ({})", file.display(), String::from_utf8_lossy(&out.stderr).trim())));
            }
            if out.stdout.len() as u64 > MAX_BYTES {
                return Err(too_big());
            }
            out.stdout
        }
    };
    Ok(bytes)
}

fn record(ctx: &Ctx, cmd: &str, detail: &str, code: i32) {
    crate::maint::record(ctx, cmd, detail, code);
}

pub fn cmd_patch_add(ctx: &Ctx, package: &str, file: &Path, this_version: bool, p: &mut dyn Prompter) -> Result<i32> {
    let text = read_as_invoking_user(ctx, file)?;
    if !is_unified_diff(&text) {
        let why = if text.trim().is_empty() || !text.lines().any(|l| l.starts_with("--- ")) { "contains no changes (an empty diff?)" } else { "is not a unified diff (expected ---, +++ and @@ lines)" };
        return Err(PortError::Precondition(format!("{} {why}", file.display())).into());
    }
    let atom = resolve(ctx, &[package.to_string()], false, p)?.remove(0);
    let cp = autounmask::parse_atom(&atom).map(|a| a.cp).unwrap_or_else(|| atom.clone());
    let installed = vdb::scan(&ctx.cfg.paths.vdb);
    let versions = vdb::versions_of(&installed, &cp);
    let version = if this_version {
        Some(versions.last().cloned().ok_or_else(|| PortError::Precondition(format!("--this-version needs {cp} to be installed")))?)
    } else {
        None
    };
    let pd = portage_dir(ctx);
    let dir = contained_patch_dir(&pd, &cp, version.as_deref())?;
    // the same patch already placed?
    if let Some(existing) = std::fs::read_dir(&dir).into_iter().flatten().flatten().find(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| t.ends_with(&text))) {
        println!("This patch is already in place: {}", existing.path().display());
        return Ok(0);
    }
    let dest = dir.join(next_name(&dir, file));
    let (add, del) = diffstat(&text);
    println!("Patch for {cp}{}: {} file(s), +{add} -{del} lines", version.as_ref().map(|v| format!(" (version {v} only)")).unwrap_or_default(), files_touched(&text).len());
    for f in files_touched(&text) {
        println!("  {f}");
    }
    println!("\n{}", text.lines().take(200).collect::<Vec<_>>().join("\n"));
    if text.lines().count() > 200 {
        println!("... ({} more lines; read the whole file before accepting)", text.lines().count() - 200);
    }
    println!("\nWill be written to {}", dest.display());
    println!("Nothing changes now: Portage applies it the next time {cp} is built, and the build fails if it does not apply.");
    if dry_run() {
        println!("Dry run: nothing was written.");
        record(ctx, "patch add", &format!("{cp} {}", file.display()), 0);
        return Ok(0);
    }
    require_root(ctx.euid, "patch add", &format!("patch add {cp} {}", file.display()))?;
    if !yes(p, "Place this patch? [y/N] ")? {
        println!("Nothing was changed.");
        record(ctx, "patch add", &format!("{cp} {}", file.display()), crate::exitcode::CANCELLED);
        return Ok(crate::exitcode::CANCELLED);
    }
    let path = change_journal(ctx);
    let id = config_journal::next_id(&path);
    std::fs::create_dir_all(&dir)?;
    let body = format!("{HEADER} on {} from {}; remove with: sudo port patch remove {id}\n{text}", crate::preflight::local_hm(now_secs()), file.display());
    std::fs::write(&dest, body)?;
    let ev = config_journal::Event {
        ts: now_secs(),
        id,
        event: "added".into(),
        file: dest.display().to_string(),
        entry: dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        kind: "patch".into(),
        cp: cp.clone(),
        mode: Some(Mode::Persistent),
        ..Default::default()
    };
    if let Err(e) = config_journal::append(&path, &[ev]) {
        eprintln!("port: WARNING: could not journal the patch ({e})");
    }
    println!("  + #{id} {}  (remove: sudo port patch remove {id})", dest.display());
    let mut code = 0;
    if !versions.is_empty() && yes(p, &format!("Rebuild {cp} now with the patch? [y/N] "))? {
        let build = || Workflow {
            name: "Rebuild with patch".into(),
            invocation: format!("patch add {cp}"),
            steps: vec![CommandStep::new(&format!("Rebuild {cp}"), "emerge", vec!["--ask".into(), "--oneshot".into(), "--verbose".into(), cp.clone()]).root().mode(RunMode::Progress)],
            stop_on_failure: ctx.cfg.behavior.stop_on_failure,
        };
        code = run_with_autounmask(ctx, &build, false, p)?.code;
        crate::commands::journal_result(ctx, id, code);
    }
    record(ctx, "patch add", &format!("{cp} {}", dest.display()), code);
    Ok(code)
}

/// Patches port placed (journal) and other files under /etc/portage/patches (yours).
pub fn cmd_patch_list(ctx: &Ctx) -> Result<i32> {
    let journal: Vec<config_journal::Entry> = config_journal::load(&change_journal(ctx)).into_iter().filter(|e| e.kind == "patch").collect();
    let root = portage_dir(ctx).join("patches");
    let mut others: Vec<PathBuf> = Vec::new();
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), out);
            } else {
                out.push(e.path());
            }
        }
    }
    walk(&root, &mut others);
    others.retain(|f| !journal.iter().any(|j| j.file == *f));
    others.sort();
    if crate::jsonout::on() {
        let ours: Vec<serde_json::Value> = journal.iter().map(|j| serde_json::json!({"id": j.id, "package": j.cp, "file": j.file, "created": j.created, "build_result": j.result, "present": j.file.exists()})).collect();
        crate::jsonout::emit(&serde_json::json!({ "port": ours, "other": others }));
        return Ok(0);
    }
    if journal.is_empty() && others.is_empty() {
        println!("No user patches under {}.", root.display());
        return Ok(0);
    }
    for j in &journal {
        println!("  #{:<4} {:<30} {}{}", j.id, j.cp, j.file.display(), if j.file.exists() { "" } else { "  (missing)" });
    }
    if !others.is_empty() {
        println!("Not placed by port (left alone):");
        for o in &others {
            println!("        {}", o.display());
        }
    }
    println!("\nRemove one: sudo port patch remove <number | category/package>");
    Ok(0)
}

pub fn cmd_patch_remove(ctx: &Ctx, target: &str, p: &mut dyn Prompter) -> Result<i32> {
    let journal: Vec<config_journal::Entry> = config_journal::load(&change_journal(ctx)).into_iter().filter(|e| e.kind == "patch").collect();
    let num = target.trim_start_matches('#');
    let picked: Vec<&config_journal::Entry> = journal
        .iter()
        .filter(|j| if num.chars().all(|c| c.is_ascii_digit()) && !num.is_empty() { j.id.to_string() == num } else { j.cp == target || j.file == Path::new(target) })
        .collect();
    if picked.is_empty() {
        println!("No patch placed by port matches '{target}'. See: port patch list");
        return Ok(crate::exitcode::PRECONDITION);
    }
    for j in &picked {
        println!("  #{} {}", j.id, j.file.display());
    }
    if dry_run() {
        println!("Dry run: nothing was removed.");
        return Ok(0);
    }
    require_root(ctx.euid, "patch remove", &format!("patch remove {target}"))?;
    if !yes(p, "Remove these patches? (the package keeps its current build until it is rebuilt) [y/N] ")? {
        println!("Nothing was changed.");
        return Ok(crate::exitcode::CANCELLED);
    }
    for j in picked {
        // only a file port wrote (its header) is deleted
        match std::fs::read_to_string(&j.file) {
            Ok(t) if t.starts_with(HEADER) => std::fs::remove_file(&j.file)?,
            Ok(_) => {
                eprintln!("port: {} was changed by someone else; left in place", j.file.display());
                continue;
            }
            Err(_) => {}
        }
        if let Some(d) = j.file.parent() {
            let _ = std::fs::remove_dir(d); // only when empty
        }
        crate::commands::journal_removed_id(ctx, j.id, "patch remove");
        println!("  - removed #{} {}", j.id, j.file.display());
        record(ctx, "patch remove", &format!("{} {}", j.cp, j.file.display()), 0);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "From abc Mon Sep 17 00:00:00 2001\nSubject: fix build with gcc 16\n\n--- a/src/main.c\n+++ b/src/main.c\n@@ -1,3 +1,4 @@\n #include <stdio.h>\n+#include <string.h>\n int main(void)\n-{ return 0; }\n+{ return 1; }\n";

    #[test]
    fn diff_detection_and_stats() {
        assert!(is_unified_diff(DIFF));
        assert!(!is_unified_diff("just some text\n"));
        assert_eq!(files_touched(DIFF), ["src/main.c"]);
        assert_eq!(diffstat(DIFF), (2, 1));
    }

    #[test]
    fn locations_and_names() {
        let pd = Path::new("/etc/portage");
        assert_eq!(patch_dir(pd, "app-editors/vim", None), PathBuf::from("/etc/portage/patches/app-editors/vim"));
        assert_eq!(patch_dir(pd, "app-editors/vim", Some("9.1")), PathBuf::from("/etc/portage/patches/app-editors/vim-9.1"));
        let d = tempfile::tempdir().unwrap();
        assert_eq!(next_name(d.path(), Path::new("/tmp/fix gcc16.diff")), "01-fix-gcc16.patch");
        std::fs::write(d.path().join("01-fix-gcc16.patch"), "x").unwrap();
        assert_eq!(next_name(d.path(), Path::new("other.patch")), "02-other.patch");
        assert!(contained_patch_dir(pd, "app-editors/vim", None).is_ok());
        assert!(contained_patch_dir(pd, "app-editors/vim", Some("9.1")).is_ok());
        for bad in ["../../../../tmp/evil", "/tmp/x", "a/../../b", "vim", "a/b/c"] {
            assert!(contained_patch_dir(pd, bad, None).is_err(), "{bad}");
        }
    }
}
