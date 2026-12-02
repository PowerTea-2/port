//! Plain-language explanations for Portage failures, read from the output of the run that
//! already failed (no extra probes). Every diagnosis names what Portage said and the next step;
//! nothing here changes the system.

/// Something port can offer to do about a failure. Every retry is shown as the exact command
/// first and runs only after a keypress; each is offered at most once per run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retry {
    /// Resolution: run the failed step again with `--backtrack=N`.
    Backtrack(u32),
    /// Resolution: same command with `--verbose-conflicts` (more detail, rarely a fix by itself).
    VerboseConflicts,
    /// Resolution: same command with `--complete-graph`.
    CompleteGraph,
    /// Resolution: same command with `--exclude <cp>` (leave that package out of this run).
    Exclude(String),
    /// Build (Tier 1): same command with `MAKEOPTS=-j1` in emerge's environment only.
    Jobs1,
    /// Build (Tier 1): `-O2` without LTO for `cp` only, via a marked package.env block
    /// (journaled, revertible with `port autounmask revert`).
    SafeFlags(String),
}

impl Retry {
    pub fn label(&self) -> String {
        match self {
            Retry::Backtrack(n) => format!("search deeper (--backtrack={n})"),
            Retry::VerboseConflicts => "show the full conflict (--verbose-conflicts)".into(),
            Retry::CompleteGraph => "consider the complete dependency graph (--complete-graph)".into(),
            Retry::Exclude(cp) => format!("leave {cp} out of this run (--exclude {cp})"),
            Retry::Jobs1 => "retry once with one make job (MAKEOPTS=-j1, this run only)".into(),
            Retry::SafeFlags(cp) => format!("build {cp} with -O2 and without LTO (marked package.env block, revertible)"),
        }
    }
    /// Extra emerge arguments (inserted before the package arguments).
    pub fn args(&self) -> Vec<String> {
        match self {
            Retry::Backtrack(n) => vec![format!("--backtrack={n}")],
            Retry::VerboseConflicts => vec!["--verbose-conflicts".into()],
            Retry::CompleteGraph => vec!["--complete-graph".into()],
            Retry::Exclude(cp) => vec![format!("--exclude={cp}")],
            Retry::Jobs1 | Retry::SafeFlags(_) => Vec::new(),
        }
    }
    /// Environment for emerge's child process only.
    pub fn env(&self) -> Vec<(String, String)> {
        match self {
            Retry::Jobs1 => vec![("MAKEOPTS".into(), "-j1".into())],
            _ => Vec::new(),
        }
    }
}

/// What a failed build log looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildFailure {
    ParallelMake,
    OutOfMemory,
    DiskFull,
    FlagsOrLto,
    Other,
}

impl BuildFailure {
    pub fn name(self) -> &'static str {
        match self {
            BuildFailure::ParallelMake => "parallel-make race",
            BuildFailure::OutOfMemory => "out of memory",
            BuildFailure::DiskFull => "disk full",
            BuildFailure::FlagsOrLto => "compiler flags or LTO",
            BuildFailure::Other => "other",
        }
    }
}

/// Classifies the tail of a failed build log (most specific first).
pub fn classify_build(lines: &[String]) -> BuildFailure {
    let low: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
    let any = |pats: &[&str]| low.iter().any(|l| pats.iter().any(|p| l.contains(p)));
    if any(&["no space left on device", "disk quota exceeded"]) {
        return BuildFailure::DiskFull;
    }
    if any(&[
        "killed signal terminated program",
        "internal compiler error: killed",
        "fatal error: killed",
        "out of memory",
        "cannot allocate memory",
        "virtual memory exhausted",
        "std::bad_alloc",
    ]) {
        return BuildFailure::OutOfMemory;
    }
    if any(&[
        "lto-wrapper: fatal error",
        "lto1: fatal error",
        "lto1: internal compiler error",
        "plugin needed to handle lto object",
        "bytecode stream",
        "unrecognized command-line option",
        "unrecognized command line option",
        "error: unknown argument",
        "unsupported option",
        "-werror=lto-type-mismatch",
        "-wodr",
    ]) {
        return BuildFailure::FlagsOrLto;
    }
    let parallel = any(&["waiting for unfinished jobs", "ninja: build stopped", "make: *** [", "make[1]: ***", "gmake"]);
    let missing_generated = any(&[
        "no rule to make target",
        "text file busy",
        "file truncated",
        "file format not recognized",
        "fatal error: ",
    ]) && any(&[".h: no such file or directory", "no rule to make target", "text file busy", "file truncated", "file format not recognized", ".mod: no such file"]);
    if parallel && missing_generated {
        return BuildFailure::ParallelMake;
    }
    BuildFailure::Other
}

/// The failed output plus the last `n` lines of the build log it names, if readable.
pub fn with_build_log(lines: &[String], n: usize) -> Vec<String> {
    let mut out = lines.to_vec();
    if let Some(p) = build_log_path(lines) {
        if let Ok(t) = std::fs::read_to_string(&p) {
            let v: Vec<&str> = t.lines().collect();
            out.extend(v[v.len().saturating_sub(n)..].iter().map(|l| crate::runner::term::strip_ansi(l)));
        }
    }
    out
}

pub fn build_log_path(lines: &[String]) -> Option<String> {
    lines.iter().find_map(|l| {
        let i = l.find("build log is located at")?;
        quoted(&l[i..]).or_else(|| l[i..].split('\'').nth(1).map(String::from))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub title: String,
    pub detail: Vec<String>,
    pub next: Vec<String>,
    pub retries: Vec<Retry>,
}

impl Diagnosis {
    fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), detail: Vec::new(), next: Vec::new(), retries: Vec::new() }
    }
    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail.push(d.into());
        self
    }
    fn next(mut self, n: impl Into<String>) -> Self {
        self.next.push(n.into());
        self
    }
}

/// Backtracking depth offered when Portage gives up on a slot conflict.
pub const DEEP_BACKTRACK: u32 = 100;

fn quoted(l: &str) -> Option<String> {
    let a = l.find('"')?;
    let b = l[a + 1..].find('"')? + a + 1;
    Some(l[a + 1..b].to_string())
}

/// `cat/pkg-1.0::repo` → `cat/pkg-1.0`
fn cpv_of(token: &str) -> String {
    token.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == ':').split("::").next().unwrap_or("").to_string()
}

/// `cat/pkg-1.0` → `cat/pkg`
fn cp_of(cpv: &str) -> String {
    match cpv.split_once('/') {
        Some((c, pv)) => match super::autounmask::split_pv(pv) {
            Some((n, _)) => format!("{c}/{n}"),
            None => cpv.to_string(),
        },
        None => cpv.to_string(),
    }
}

fn mask_reason(l: &str) -> Option<(String, String)> {
    // "- cat/pkg-1.0::gentoo (masked by: EAPI 9)"
    let t = l.trim().strip_prefix("- ")?;
    let (pkg, rest) = t.split_once(" (masked by: ")?;
    Some((cpv_of(pkg), rest.trim_end_matches(')').to_string()))
}

/// Reads ANSI-stripped Portage output and explains what went wrong, most specific first.
/// `args` are the arguments the failed command ran with (to avoid offering what was already tried).
pub fn analyze(lines: &[String], args: &[String]) -> Vec<Diagnosis> {
    let mut out: Vec<Diagnosis> = Vec::new();
    let has = |needle: &str| lines.iter().any(|l| l.contains(needle));
    let has_arg = |a: &str| args.iter().any(|x| x == a || x.starts_with(&format!("{a}=")));
    let backtrack_tried = args.iter().any(|a| a.strip_prefix("--backtrack=").and_then(|n| n.parse::<u32>().ok()).map_or(false, |n| n >= DEEP_BACKTRACK));

    // Not found at all.
    for l in lines {
        if l.contains("there are no ebuilds to satisfy") || l.contains("there are no binary packages to satisfy") {
            let what = quoted(l).unwrap_or_default();
            let bin = l.contains("binary packages");
            let mut d = Diagnosis::new(format!("No package matches \"{what}\""));
            if bin {
                d = d
                    .detail("Binary-only mode is on and no binary package provides it.")
                    .next("Allow compiling: drop --binpkg-only / use --binpkg=remote, or check your binhost.");
            } else {
                d = d
                    .detail("None of your enabled repositories has it (or the repository index is out of date).")
                    .next(format!("Search for it:  port search {}", what.rsplit('/').next().unwrap_or(&what)))
                    .next("Refresh the repositories:  sudo port sync")
                    .next("It may live in an overlay, e.g. GURU:  sudo eselect repository enable guru && sudo port sync");
            }
            out.push(d);
        } else if l.contains("there are no ebuilds built with USE flags to satisfy") {
            let what = quoted(l).unwrap_or_default();
            out.push(
                Diagnosis::new(format!("\"{what}\" is needed with USE flags no available version has"))
                    .detail("A dependency asks for a USE combination that is impossible (or masked by your profile).")
                    .next("Read the lines after \"required by\" above to see which package asks for it.")
                    .next("Check use.mask/use.force of your profile:  port info <pkg> --uses"),
            );
        }
    }

    // Masked with no suggestion Portage could make (autounmask cannot help).
    let masked: Vec<(String, String)> = lines.iter().filter_map(|l| mask_reason(l)).collect();
    if !masked.is_empty() && !has("changes are necessary to proceed") {
        let mut d = Diagnosis::new("Every available version is masked");
        for (p, why) in &masked {
            d = d.detail(format!("{p}: masked by {why}"));
        }
        let reasons: String = masked.iter().map(|(_, w)| w.to_lowercase()).collect::<Vec<_>>().join(" ");
        if reasons.contains("eapi") {
            d = d.next("It needs a newer Portage. Update Portage first:  sudo port raw-emerge --ask --oneshot sys-apps/portage");
        }
        if reasons.contains("keyword") || reasons.contains("package.mask") || reasons.contains("license") {
            let atom = masked.first().map(|(p, _)| format!("={p}")).unwrap_or_default();
            d = d.next(format!("Let port propose the config changes (shown before anything is written):  sudo port autounmask '{atom}'"));
        }
        if reasons.contains("profile") {
            d = d.next("It is masked by your profile (not usable on this architecture/profile); pick another package or profile.");
        }
        if reasons.contains("invalid") || reasons.contains("corruption") {
            d = d.next("The ebuild is broken in your copy of the repository:  sudo port sync");
        }
        out.push(d);
    }

    // REQUIRED_USE.
    if let Some(i) = lines.iter().position(|l| l.contains("REQUIRED_USE flag constraints are unsatisfied")) {
        let pkg = lines[..i]
            .iter()
            .rev()
            .find_map(|l| l.trim().strip_prefix("- ").map(|t| cpv_of(t.split_whitespace().next().unwrap_or(""))))
            .unwrap_or_default();
        let constraint: Vec<String> = lines[i + 1..].iter().map(|l| l.trim().to_string()).take_while(|l| !l.is_empty()).collect();
        let mut d = Diagnosis::new(format!("{} needs a different USE flag combination", if pkg.is_empty() { "A package".to_string() } else { pkg.clone() }));
        for c in &constraint {
            d = d.detail(format!("rule: {c}"));
        }
        let hint = constraint.iter().find_map(|c| {
            let kind = ["exactly-one-of", "any-of", "at-most-one-of"].into_iter().find(|k| c.contains(k))?;
            let inner = c.split_once('(')?.1.split_once(')')?.0;
            let flags: Vec<&str> = inner.split_whitespace().collect();
            Some((kind, flags))
        });
        let cp = cp_of(&pkg);
        match hint {
            Some(("exactly-one-of", f)) | Some(("any-of", f)) if !f.is_empty() && !cp.is_empty() => {
                d = d.next(format!("Choose one of: {}, then add it, e.g.:  echo '{cp} {}' | sudo tee -a /etc/portage/package.use/{}", f.join(", "), f[f.len() - 1], cp.replace('/', "-")));
            }
            Some(("at-most-one-of", f)) if !f.is_empty() && !cp.is_empty() => {
                d = d.next(format!("Disable all but one of: {}  (sudo port edit package.use)", f.join(", ")));
            }
            _ => {
                d = d.next("Adjust the flags in /etc/portage/package.use (sudo port edit package.use).");
            }
        }
        out.push(d);
    }

    // Slot conflicts and skipped updates: Portage gave up searching.
    let slot = has("Multiple package instances within a single package slot") || has("slot conflict");
    let skipped = has("update(s) have been skipped due to unsatisfied dependencies") || has("have been skipped due to slot conflicts");
    if slot || skipped {
        let mut d = Diagnosis::new(if slot { "Slot conflict: two versions of a package are wanted at once" } else { "Some updates were skipped" });
        d = d.detail("Portage stopped searching for a solution before finding one.");
        let conflicted = conflict_packages(lines);
        for c in &conflicted {
            d = d.detail(format!("in conflict: {c}"));
        }
        if !backtrack_tried {
            d.retries.push(Retry::Backtrack(DEEP_BACKTRACK));
        } else {
            d = d
                .next("A deeper search did not help. Update the packages named in the conflict first, one at a time.")
                .next("Or rebuild against the new version:  sudo port raw-emerge -av1 <package from the conflict>");
        }
        resolution_retries(&mut d, args, &conflicted, &has_arg);
        out.push(d);
    }

    // Blockers.
    let blockers: Vec<String> = lines
        .iter()
        .filter(|l| l.contains("[blocks B") || l.contains("is hard blocking") || l.contains("is blocking"))
        .map(|l| l.trim().to_string())
        .collect();
    if !blockers.is_empty() && (has("cannot be installed at the same time") || has("Error: The above package list contains packages")) {
        let mut d = Diagnosis::new("Two packages cannot be installed together");
        for b in blockers.iter().take(5) {
            d = d.detail(b.clone());
        }
        // `[blocks B ] old ("old" is blocking new-2.0)`: the quoted atom is the one in the way.
        let blocked: Option<String> = blockers.iter().find_map(|b| {
            let a = quoted(b)?;
            let a = a.trim_start_matches('!');
            match super::autounmask::parse_atom(a) {
                Some(at) => Some(at.cp),
                None => Some(a.to_string()).filter(|x| x.contains('/')),
            }
        });
        d = d.next(match &blocked {
            Some(p) if !p.is_empty() => format!("If you no longer need it, remove the package in the way first:  sudo port remove {p}"),
            _ => "Remove one of the blocking packages first (sudo port remove <pkg>), then try again.".into(),
        });
        resolution_retries(&mut d, args, &[], &has_arg);
        out.push(d);
    }

    // Circular dependencies.
    if has("circular dependencies") {
        let mut d = Diagnosis::new("Circular dependency");
        for l in lines.iter().filter(|l| l.contains("(Change USE:")) {
            d = d.detail(l.trim().to_string());
        }
        out.push(d.next("Apply one of the USE changes Portage lists above for a single build (e.g. USE=\"-flag\" sudo port raw-emerge -1 <pkg>), then update normally."));
    }

    // Fetching.
    if let Some(l) = lines.iter().find(|l| l.contains("has fetch restriction turned on")) {
        let pkg = l.trim().trim_start_matches('!').trim().split_whitespace().next().map(cpv_of).unwrap_or_default();
        out.push(
            Diagnosis::new(format!("{pkg} must be downloaded by hand (fetch restriction)"))
                .detail("The licence forbids automatic downloads. Portage printed the URL and file names above.")
                .next("Download the file(s), move them into your DISTDIR (usually /var/cache/distfiles), and run the same command again."),
        );
    } else if has("Fetch failed for") || has("Couldn't download") {
        let pkg = lines.iter().find_map(|l| l.split_once("Fetch failed for").map(|(_, r)| cpv_of(r.trim().split_whitespace().next().unwrap_or("")))).unwrap_or_default();
        out.push(
            Diagnosis::new(format!("Download failed{}", if pkg.is_empty() { String::new() } else { format!(" for {pkg}") }))
                .detail("No mirror delivered the source files.")
                .next("Check the network, then try again; if it persists, sync (the file may have moved):  sudo port sync"),
        );
    }
    if has("Digest verification failed") || has("Manifest verification failed") {
        out.push(
            Diagnosis::new("Checksum mismatch")
                .detail("The downloaded file or the repository does not match its Manifest.")
                .next("Sync the repository and try again:  sudo port sync"),
        );
    }

    // Build failure (Phase 5: classify the log tail, offer reversible Tier 1 retries).
    if let Some(l) = lines.iter().find(|l| l.contains("* ERROR:") && l.contains("failed (")) {
        let after = l.split_once("ERROR:").map(|x| x.1.trim()).unwrap_or("");
        let pkg = cpv_of(after.split_whitespace().next().unwrap_or(""));
        let cp = cp_of(&pkg);
        let phase = after.split_once("failed (").and_then(|x| x.1.split_once(" phase")).map(|x| x.0.to_string()).unwrap_or_default();
        let mut d = Diagnosis::new(format!("{pkg} failed to build{}", if phase.is_empty() { String::new() } else { format!(" ({phase} phase)") }));
        let class = classify_build(lines);
        d = d.detail(format!("Looks like: {}", class.name()));
        if let Some(p) = build_log_path(lines) {
            d = d.detail(format!("Build log: {p}"));
        }
        let building = matches!(phase.as_str(), "compile" | "configure" | "install" | "test" | "prepare" | "");
        let make_jobs_tried = env_has(args, "MAKEOPTS=-j1");
        match class {
            BuildFailure::OutOfMemory => {
                d = d.detail("The compiler was killed: the machine ran out of memory.").next("Fewer parallel jobs need less RAM; `port tune` estimates a safe number from your past builds.");
                if !make_jobs_tried {
                    d.retries.push(Retry::Jobs1);
                }
            }
            BuildFailure::DiskFull => {
                d = d.detail("The disk is full.").next("Free space:  sudo port clean --distfiles   (and check PORTAGE_TMPDIR)");
            }
            BuildFailure::ParallelMake => {
                d = d.detail("Files were used before a parallel job finished writing them (a build-system race).").next("Please report it to bugs.gentoo.org; -j1 usually works around it.");
                if !make_jobs_tried {
                    d.retries.push(Retry::Jobs1);
                }
            }
            BuildFailure::FlagsOrLto => {
                d = d.detail("The compiler rejected your optimisation flags or LTO for this package.");
                // the name becomes a file under /etc/portage/env: only Portage's own syntax
                if cp.contains('/') && crate::resolver::validate_query(&cp).is_ok() {
                    d.retries.push(Retry::SafeFlags(cp.clone()));
                }
            }
            BuildFailure::Other => {
                d = d
                    .next("Look at the end of the build log for the first \"error:\" line.")
                    .next(format!("Search the Gentoo bug tracker for it:  https://bugs.gentoo.org/buglist.cgi?quicksearch={cp}"))
                    .next("Collect the details for a bug report:  port doctor --report")
                    .next(format!("If you have a fix (bug tracker, upstream), place it for the next build:  sudo port patch add {cp} fix.patch"));
                if building && !make_jobs_tried {
                    d.retries.push(Retry::Jobs1);
                }
            }
        }
        out.push(d);
    } else if has("No space left on device") {
        out.push(Diagnosis::new("The disk is full").next("Free space:  sudo port clean --distfiles"));
    }

    out
}

/// `cat/pkg:slot` lines Portage prints under a slot conflict.
pub fn conflict_packages(lines: &[String]) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    let Some(i) = lines.iter().position(|l| l.contains("slot conflict")) else { return v };
    for l in &lines[i + 1..] {
        let t = l.trim();
        if t.contains(' ') || !t.contains('/') || !t.contains(':') || t.starts_with('(') || t.starts_with('!') {
            continue;
        }
        let cp = t.split(':').next().unwrap_or("").to_string();
        if super::autounmask::parse_atom(&cp).is_some() && !v.contains(&cp) {
            v.push(cp);
        }
    }
    v
}

fn env_has(args: &[String], kv: &str) -> bool {
    args.iter().any(|a| a == kv)
}

/// Resolution retries (Phase 3): not offered again once the failed command already had them, and
/// never `--exclude` of a package that was asked for by name.
fn resolution_retries(d: &mut Diagnosis, args: &[String], conflicted: &[String], has_arg: &dyn Fn(&str) -> bool) {
    if !has_arg("--complete-graph") {
        d.retries.push(Retry::CompleteGraph);
    }
    if !has_arg("--verbose-conflicts") {
        d.retries.push(Retry::VerboseConflicts);
    }
    let requested = |cp: &str| args.iter().any(|a| !a.starts_with('-') && (a == cp || super::autounmask::parse_atom(a).map_or(false, |x| x.cp == cp)));
    for cp in conflicted {
        if !requested(cp) && !args.iter().any(|a| a == &format!("--exclude={cp}")) {
            d.retries.push(Retry::Exclude(cp.clone()));
        }
    }
}

pub fn render(ds: &[Diagnosis]) -> String {
    let mut s = String::new();
    for d in ds {
        s.push_str(&format!("\n▶ {}\n", d.title));
        for l in &d.detail {
            s.push_str(&format!("    {l}\n"));
        }
        for n in &d.next {
            s.push_str(&format!("  → {n}\n"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    #[test]
    fn not_found_suggests_search_and_overlay() {
        let d = analyze(&l("\nemerge: there are no ebuilds to satisfy \"app-misc/frobnicate\".\n"), &[]);
        assert_eq!(d.len(), 1);
        assert!(d[0].title.contains("app-misc/frobnicate"));
        assert!(d[0].next.iter().any(|n| n.contains("port search frobnicate")));
        assert!(d[0].next.iter().any(|n| n.contains("guru")));
    }

    #[test]
    fn eapi_mask_suggests_updating_portage() {
        let out = "!!! All ebuilds that could satisfy \"x/y\" have been masked.\n!!! One of the following masked packages is required to complete your request:\n- x/y-2::gentoo (masked by: EAPI 9)\n";
        let d = analyze(&l(out), &[]);
        assert_eq!(d.len(), 1);
        assert!(d[0].detail[0].contains("x/y-2: masked by EAPI 9"));
        assert!(d[0].next[0].contains("sys-apps/portage"));
    }

    #[test]
    fn required_use_offers_a_line() {
        let out = "!!! The ebuild selected to satisfy \"media-gfx/blender\" has unmet requirements.\n- media-gfx/blender-4.2.1::gentoo USE=\"-cycles\" ABI_X86=\"(64)\"\n\n  The following REQUIRED_USE flag constraints are unsatisfied:\n    exactly-one-of ( python_single_target_python3_11 python_single_target_python3_12 )\n\n";
        let d = analyze(&l(out), &[]);
        assert_eq!(d.len(), 1);
        assert!(d[0].title.starts_with("media-gfx/blender-4.2.1"));
        assert!(d[0].next[0].contains("media-gfx/blender python_single_target_python3_12"), "{:?}", d[0].next);
    }

    #[test]
    fn slot_conflict_offers_backtrack_once() {
        let out = "!!! Multiple package instances within a single package slot have been pulled\n!!! into the dependency graph, resulting in a slot conflict:\n";
        assert_eq!(analyze(&l(out), &[])[0].retries[0], Retry::Backtrack(DEEP_BACKTRACK));
        let again = analyze(&l(out), &["--backtrack=100".into(), "--complete-graph".into(), "--verbose-conflicts".into()]);
        assert!(again[0].retries.is_empty());
    }

    #[test]
    fn build_failure_oom() {
        let out = " * ERROR: dev-qt/qtwebengine-6.7.2::gentoo failed (compile phase):\n * The complete build log is located at '/var/tmp/portage/dev-qt/qtwebengine-6.7.2/temp/build.log'.\nc++: fatal error: Killed signal terminated program cc1plus\n";
        let d = analyze(&l(out), &[]);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].title, "dev-qt/qtwebengine-6.7.2 failed to build (compile phase)");
        assert_eq!(d[0].detail[0], "Looks like: out of memory");
        assert!(d[0].detail[1].ends_with("temp/build.log"));
        assert_eq!(d[0].retries, [Retry::Jobs1]);
        assert!(analyze(&l(out), &["MAKEOPTS=-j1".into()])[0].retries.is_empty());
    }

    #[test]
    fn slot_conflict_offers_exclude_for_packages_not_asked_for() {
        let out = "!!! Multiple package instances within a single package slot have been pulled\n!!! into the dependency graph, resulting in a slot conflict:\n\ndev-libs/openssl:0\n\n  (dev-libs/openssl-3.0.13:0/3::gentoo, ebuild scheduled for merge) pulled in by\n    (no parents)\n\nmedia-libs/x:0\n";
        let d = analyze(&l(out), &["--ask".into(), "media-libs/x".into()]);
        assert!(d[0].retries.contains(&Retry::Exclude("dev-libs/openssl".into())));
        assert!(!d[0].retries.contains(&Retry::Exclude("media-libs/x".into())));
        assert_eq!(Retry::Exclude("a/b".into()).args(), ["--exclude=a/b"]);
    }

    #[test]
    fn blockers_name_the_package() {
        let out = "[blocks B      ] app-misc/old (\"app-misc/old\" is soft blocking app-misc/new-2.0)\n\n * Error: The above package list contains packages which cannot be\n * installed at the same time on the same system.\n";
        let d = analyze(&l(out), &[]);
        assert_eq!(d.len(), 1);
        assert!(d[0].next[0].contains("sudo port remove app-misc/old"), "{:?}", d[0].next);
    }

    #[test]
    fn fetch_restriction() {
        let d = analyze(&l("!!! games-fps/foo-1.0 has fetch restriction turned on.\n"), &[]);
        assert!(d[0].title.starts_with("games-fps/foo-1.0 must be downloaded"));
    }

    #[test]
    fn autounmask_output_alone_is_not_a_mask_diagnosis() {
        let out = "The following keyword changes are necessary to proceed:\n=a/b-1 ~amd64\n- a/b-1::gentoo (masked by: ~amd64 keyword)\n";
        assert!(analyze(&l(out), &[]).is_empty());
    }

    #[test]
    fn unknown_failure_says_nothing() {
        assert!(analyze(&l("something odd happened\n"), &[]).is_empty());
    }
}
