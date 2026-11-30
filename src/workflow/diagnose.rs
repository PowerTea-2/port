//! Plain-language explanations for Portage failures, read from the output of the run that
//! already failed (no extra probes). Every diagnosis names what Portage said and the next step;
//! nothing here changes the system.

/// Something port can offer to do about a failure (always confirmed first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retry {
    /// Run the failed step again with `--backtrack=N`.
    Backtrack(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    pub title: String,
    pub detail: Vec<String>,
    pub next: Vec<String>,
    pub retry: Option<Retry>,
}

impl Diagnosis {
    fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), detail: Vec::new(), next: Vec::new(), retry: None }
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
        if !backtrack_tried {
            d = d.next(format!("Retry with a deeper search (--backtrack={DEEP_BACKTRACK}); port can do this for you."));
            d.retry = Some(Retry::Backtrack(DEEP_BACKTRACK));
        } else {
            d = d
                .next("A deeper search did not help. Update the packages named in the conflict first, one at a time.")
                .next("Or rebuild against the new version:  sudo port raw-emerge -av1 <package from the conflict>");
        }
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
        d = d.next(match blocked {
            Some(p) if !p.is_empty() => format!("If you no longer need it, remove the package in the way first:  sudo port remove {p}"),
            _ => "Remove one of the blocking packages first (sudo port remove <pkg>), then try again.".into(),
        });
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

    // Build failure.
    if let Some(l) = lines.iter().find(|l| l.contains("* ERROR:") && l.contains("failed (")) {
        let after = l.split_once("ERROR:").map(|x| x.1.trim()).unwrap_or("");
        let pkg = cpv_of(after.split_whitespace().next().unwrap_or(""));
        let phase = after.split_once("failed (").and_then(|x| x.1.split_once(" phase")).map(|x| x.0.to_string()).unwrap_or_default();
        let log = lines.iter().find_map(|l| {
            let i = l.find("build log is located at")?;
            quoted(&l[i..]).or_else(|| l[i..].split('\'').nth(1).map(String::from))
        });
        let mut d = Diagnosis::new(format!("{pkg} failed to build{}", if phase.is_empty() { String::new() } else { format!(" ({phase} phase)") }));
        if let Some(p) = &log {
            d = d.detail(format!("Build log: {p}"));
        }
        let oom = lines.iter().any(|l| {
            let l = l.to_lowercase();
            l.contains("killed signal terminated program") || l.contains("internal compiler error: killed") || l.contains("fatal error: killed") || l.contains("out of memory") || l.contains("cannot allocate memory")
        });
        let disk = has("No space left on device");
        if oom {
            d = d
                .detail("The compiler was killed: the machine ran out of memory.")
                .next("Build with fewer jobs, e.g.:  MAKEOPTS=\"-j2\" sudo port install <pkg>   (see `port tune`)");
        }
        if disk {
            d = d.detail("The disk is full.").next("Free space:  sudo port clean --distfiles   (and check PORTAGE_TMPDIR)");
        }
        if !oom && !disk {
            d = d
                .next("Look at the end of the build log for the first \"error:\" line.")
                .next(format!("Search the Gentoo bug tracker for it:  https://bugs.gentoo.org/buglist.cgi?quicksearch={}", cp_of(&pkg)));
        }
        out.push(d);
    } else if has("No space left on device") {
        out.push(Diagnosis::new("The disk is full").next("Free space:  sudo port clean --distfiles"));
    }

    out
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
        assert_eq!(analyze(&l(out), &[])[0].retry, Some(Retry::Backtrack(DEEP_BACKTRACK)));
        assert_eq!(analyze(&l(out), &["--backtrack=100".into()])[0].retry, None);
    }

    #[test]
    fn build_failure_oom() {
        let out = " * ERROR: dev-qt/qtwebengine-6.7.2::gentoo failed (compile phase):\n * The complete build log is located at '/var/tmp/portage/dev-qt/qtwebengine-6.7.2/temp/build.log'.\nc++: fatal error: Killed signal terminated program cc1plus\n";
        let d = analyze(&l(out), &[]);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].title, "dev-qt/qtwebengine-6.7.2 failed to build (compile phase)");
        assert!(d[0].detail[0].ends_with("temp/build.log"));
        assert!(d[0].next[0].contains("MAKEOPTS"));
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
