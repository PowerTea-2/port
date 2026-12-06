//! Installed packages nothing needs: not in @world or @system, and no other installed package
//! depends on them (any *DEPEND, every alternative of an `||` group counts, so this errs on the
//! side of keeping). A read-only preview of what `emerge --depclean` would remove; Portage decides.
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Orphan {
    pub cpv: String,
    /// None: nothing depends on it. Some(names): only these orphans do.
    pub only_needed_by: Option<Vec<String>>,
}

/// `installed`: (cpv, cp, cps it depends on). `keep`: cps of @world and @system.
pub fn find(installed: &[(String, String, BTreeSet<String>)], keep: &BTreeSet<String>) -> Vec<Orphan> {
    // who needs each cp (by cpv), ignoring a package's dependency on itself
    let mut needed_by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (cpv, cp, deps) in installed {
        for d in deps.iter().filter(|d| *d != cp) {
            needed_by.entry(d.as_str()).or_default().push(cpv.as_str());
        }
    }
    let mut gone: BTreeSet<&str> = BTreeSet::new();
    let mut out: Vec<Orphan> = Vec::new();
    // repeat: a package needed only by packages already found is found next round
    loop {
        let mut round = Vec::new();
        for (cpv, cp, _) in installed {
            if gone.contains(cpv.as_str()) || keep.contains(cp) {
                continue;
            }
            let users: Vec<&str> = needed_by.get(cp.as_str()).map(|v| v.iter().copied().filter(|u| *u != cpv.as_str()).collect()).unwrap_or_default();
            if users.iter().all(|u| gone.contains(u)) {
                round.push(Orphan { cpv: cpv.clone(), only_needed_by: (!users.is_empty()).then(|| users.iter().map(|u| u.to_string()).collect()) });
            }
        }
        if round.is_empty() {
            break;
        }
        for o in &round {
            gone.insert(installed.iter().find(|(c, _, _)| *c == o.cpv).map(|(c, _, _)| c.as_str()).unwrap_or_default());
        }
        out.extend(round);
    }
    out.sort_by(|a, b| a.cpv.cmp(&b.cpv));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(cpv: &str, cp: &str, deps: &[&str]) -> (String, String, BTreeSet<String>) {
        (cpv.into(), cp.into(), deps.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn chains_world_system_and_self_deps() {
        let installed = vec![
            pkg("app-editors/vim-9.1", "app-editors/vim", &["dev-libs/libsodium", "sys-libs/ncurses"]),
            pkg("sys-libs/ncurses-6.5", "sys-libs/ncurses", &[]),
            pkg("dev-libs/libsodium-1.0", "dev-libs/libsodium", &[]),
            pkg("app-misc/leftover-1", "app-misc/leftover", &["dev-libs/onlyleft", "app-misc/leftover"]),
            pkg("dev-libs/onlyleft-2", "dev-libs/onlyleft", &[]),
            pkg("sys-apps/which-2.21", "sys-apps/which", &[]),
        ];
        let keep: BTreeSet<String> = ["app-editors/vim", "sys-apps/which"].iter().map(|s| s.to_string()).collect();
        let o = find(&installed, &keep);
        assert_eq!(
            o,
            vec![
                Orphan { cpv: "app-misc/leftover-1".into(), only_needed_by: None },
                Orphan { cpv: "dev-libs/onlyleft-2".into(), only_needed_by: Some(vec!["app-misc/leftover-1".into()]) },
            ]
        );
    }
}
