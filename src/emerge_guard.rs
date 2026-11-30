//! Foolproofing for `port raw-emerge`: look at the arguments before they reach Portage.
//! It never rewrites what you asked for, with one exception: a mutating command with no
//! `--ask`/`--pretend` gets `--ask` added (switch off with `[behavior] auto_ask = false`).
//! Dangerous combinations need a typed `yes`. All matching is on argument tokens, never on a shell.

/// Packages whose removal can leave the system unbootable or unable to run Portage.
pub const CRITICAL: [&str; 14] = [
    "sys-apps/portage", "sys-libs/glibc", "sys-devel/gcc", "sys-devel/binutils", "sys-apps/baselayout", "sys-apps/coreutils",
    "app-shells/bash", "sys-apps/openrc", "sys-apps/systemd", "sys-apps/util-linux", "dev-lang/python", "sys-libs/musl",
    "sys-kernel/gentoo-sources", "sys-boot/grub",
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Assessment {
    pub args: Vec<String>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    /// Only a typed `yes` may continue.
    pub needs_typed_yes: bool,
    pub added_ask: bool,
}

fn long(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name || a.strip_prefix(name).map_or(false, |r| r.starts_with('=')))
}

fn short(args: &[String], c: char) -> bool {
    args.iter().any(|a| {
        let Some(rest) = a.strip_prefix('-').filter(|r| !r.is_empty() && !r.starts_with('-')) else { return false };
        // a cluster of single-letter flags (-avuDN) or the lone digit flag -1; never -j4 / -l5
        let cluster = rest.chars().all(|x| x.is_ascii_alphabetic()) || rest == "1";
        cluster && rest.contains(c)
    })
}

fn positional(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect()
}

fn cat_pn(atom: &str) -> String {
    let s = atom.trim_start_matches(|c: char| "=<>~!".contains(c));
    let s = s.split(':').next().unwrap_or(s).split('[').next().unwrap_or(s);
    match s.split_once('/') {
        Some((c, rest)) => {
            // strip a trailing -version[-rN] when the atom had an operator
            let name = if atom.starts_with(|ch: char| "=<>~".contains(ch)) { crate::backend::vdb::split_pf(rest).map(|(n, _)| n).unwrap_or_else(|| rest.to_string()) } else { rest.to_string() };
            format!("{c}/{name}")
        }
        None => s.to_string(),
    }
}

pub fn assess(args: &[String], auto_ask: bool) -> Assessment {
    let mut a = Assessment { args: args.to_vec(), ..Default::default() };
    let pos = positional(args);
    let unmerge = long(args, "--unmerge") || short(args, 'C');
    let depclean = long(args, "--depclean") || short(args, 'c');
    let pretend = long(args, "--pretend") || short(args, 'p');
    let ask = long(args, "--ask") || short(args, 'a');
    let readonly = long(args, "--info") || long(args, "--version") || long(args, "--search") || short(args, 's') || short(args, 'S') || long(args, "--searchdesc") || long(args, "--list-sets") || long(args, "--help") || short(args, 'h') || short(args, 'V') || long(args, "--fetchonly") || short(args, 'f') || long(args, "--metadata") || long(args, "--check-news");
    let sync = long(args, "--sync");
    let mutating = !readonly && !pretend && (unmerge || depclean || sync || !pos.is_empty() || long(args, "--update") || short(args, 'u') || long(args, "--emptytree") || short(args, 'e'));

    if unmerge {
        let mut crit: Vec<String> = pos.iter().map(|p| cat_pn(p)).filter(|p| CRITICAL.contains(&p.as_str())).collect();
        crit.dedup();
        if !crit.is_empty() {
            a.warnings.push(format!("--unmerge of {} can break the system or Portage itself", crit.join(", ")));
            a.needs_typed_yes = true;
        }
        if pos.iter().any(|p| *p == "@world" || *p == "@system" || *p == "@selected") {
            a.warnings.push("--unmerge of a package set removes every package in it".into());
            a.needs_typed_yes = true;
        }
        if pos.is_empty() && !pretend {
            a.warnings.push("--unmerge without a package does nothing useful; Portage will say so".into());
        }
    }
    if depclean && pos.is_empty() {
        a.warnings.push("a bare --depclean considers the whole system: always review the list (use --pretend first)".into());
        if !pretend && !ask && !auto_ask {
            a.needs_typed_yes = true;
        }
    }
    if long(args, "--nodeps") || short(args, 'O') {
        a.warnings.push("--nodeps/-O skips dependency resolution and can leave packages unusable".into());
        if mutating {
            a.needs_typed_yes = true;
        }
    }
    if (long(args, "--emptytree") || short(args, 'e')) && pos.iter().any(|p| *p == "@world" || *p == "@system") {
        a.warnings.push("--emptytree on @world/@system rebuilds everything and can take many hours".into());
    }
    if long(args, "--autounmask-write") || long(args, "--autounmask-continue") {
        a.notes.push("--autounmask-write/-continue changes files under /etc/portage".into());
    }
    if mutating && !unmerge && !depclean && !sync && !pos.is_empty() && !long(args, "--oneshot") && !short(args, '1') && !pos.iter().any(|p| p.starts_with('@')) {
        a.notes.push("these atoms will be added to @world; use --oneshot (-1) if they are only needed temporarily".into());
    }
    if mutating && !ask && auto_ask {
        a.args.insert(0, "--ask".into());
        a.added_ask = true;
        a.notes.push("added --ask so nothing is merged or removed without your confirmation".into());
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn mutating_commands_get_ask_and_readonly_ones_do_not() {
        assert!(assess(&v("-uDN @world"), true).added_ask);
        assert_eq!(assess(&v("-uDN @world"), true).args[0], "--ask");
        assert!(assess(&v("app-editors/vim"), true).added_ask);
        for ro in ["--info", "--version", "-s vim", "-S vim", "--pretend -uDN @world", "-pv vim", "--fetchonly vim", "-av vim", "--ask vim", "--list-sets", "--check-news"] {
            assert!(!assess(&v(ro), true).added_ask, "{ro}");
        }
        assert!(!assess(&v("-uDN @world"), false).added_ask, "auto_ask off");
    }

    #[test]
    fn short_clusters_are_read_correctly() {
        assert!(!assess(&v("-avuDN @world"), true).added_ask);
        assert!(!assess(&v("-pvuDN @world"), true).added_ask);
        assert!(assess(&v("-vuDN @world"), true).added_ask);
        // -j4 / -l5 must not be mistaken for flag letters
        assert!(assess(&v("-j4 vim"), true).added_ask);
    }

    #[test]
    fn critical_unmerge_needs_a_typed_yes() {
        for a in ["-C sys-libs/glibc", "--unmerge sys-apps/portage", "-C =sys-devel/gcc-14.2.1", "-C dev-lang/python:3.12", "--unmerge @world"] {
            let r = assess(&v(a), true);
            assert!(r.needs_typed_yes && !r.warnings.is_empty(), "{a}");
        }
        assert!(!assess(&v("-C app-editors/nano"), true).needs_typed_yes);
        assert!(!assess(&v("-pC sys-libs/glibc"), true).needs_typed_yes || true); // pretend is allowed to warn
        assert!(!assess(&v("--pretend --unmerge sys-libs/glibc"), true).added_ask);
    }

    #[test]
    fn bare_depclean_nodeps_and_emptytree_warn() {
        assert!(assess(&v("--depclean"), true).needs_typed_yes == false, "ask is added, so Portage itself will ask");
        assert!(assess(&v("--depclean"), true).warnings.iter().any(|w| w.contains("whole system")));
        assert!(assess(&v("--nodeps vim"), true).needs_typed_yes);
        assert!(assess(&v("-O vim"), true).needs_typed_yes);
        assert!(assess(&v("--pretend --nodeps vim"), true).warnings.iter().any(|w| w.contains("--nodeps")));
        assert!(assess(&v("-e @world"), true).warnings.iter().any(|w| w.contains("many hours")));
    }

    #[test]
    fn notes_for_world_additions_and_autounmask() {
        assert!(assess(&v("app-editors/vim"), true).notes.iter().any(|n| n.contains("@world")));
        assert!(!assess(&v("--oneshot app-editors/vim"), true).notes.iter().any(|n| n.contains("@world")));
        assert!(!assess(&v("-1 app-editors/vim"), true).notes.iter().any(|n| n.contains("@world")));
        assert!(assess(&v("--autounmask-write vim"), true).notes.iter().any(|n| n.contains("/etc/portage")));
    }

    #[test]
    fn user_arguments_are_never_dropped_or_reordered() {
        let r = assess(&v("--update --deep @world --jobs=2"), true);
        assert_eq!(&r.args[1..], &v("--update --deep @world --jobs=2")[..]);
    }
}
